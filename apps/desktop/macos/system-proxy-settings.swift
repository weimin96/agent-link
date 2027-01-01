// Experimental transaction implementation for the native system-proxy lease.
// Intentionally not included in desktop packaging or the runtime command surface.
// A signed guardian that can restore without further prompting, and acceptance
// of commit + apply in a disposable authorized macOS session, are prerequisites.
import Foundation
import CoreFoundation
import CryptoKit
import Security
import SystemConfiguration

private let pacEnable = kSCPropNetProxiesProxyAutoConfigEnable as String
private let pacURL = kSCPropNetProxiesProxyAutoConfigURLString as String
private let pacScript = kSCPropNetProxiesProxyAutoConfigJavaScript as String

enum ProxySettingsFailure: Error, Equatable {
    case scopeUnavailable
    case invalidMarker
    case invalidConfiguration
    case preferencesUnavailable
    case preferencesLocked(Int32)
    case updateFailed
    case applyUnconfirmed
}

struct MacProxyObservation: Equatable {
    let scope: String
    let fingerprint: Data
    let directOnly: Bool
    let previousPACFlagPresent: Bool
}

enum MacProxyInstall: Equatable { case installed, changed }
enum MacProxyRestore: Equatable { case restored, notOwned }

// Scope/marker shapes match the Rust lease boundary. A marker is exclusively
// a generated, high-entropy path at the literal IPv4 loopback address.
private func validateScope(_ value: String) throws {
    guard UUID(uuidString: value) != nil, value.utf8.count == 36 else {
        throw ProxySettingsFailure.scopeUnavailable
    }
}

private func validateMarker(_ value: String) throws {
    let prefix = "http://127.0.0.1:"
    guard value.hasPrefix(prefix), value.utf8.count < 100 else {
        throw ProxySettingsFailure.invalidMarker
    }
    let tail = value.dropFirst(prefix.count).split(separator: "/", omittingEmptySubsequences: false)
    guard tail.count == 2, let port = UInt16(tail[0]), port > 0,
          String(port) == tail[0], tail[1].hasPrefix("agentlink-"), tail[1].hasSuffix(".pac") else {
        throw ProxySettingsFailure.invalidMarker
    }
    let token = tail[1].dropFirst("agentlink-".count).dropLast(".pac".count)
    guard token.utf8.count == 48,
          token.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) else {
        throw ProxySettingsFailure.invalidMarker
    }
}

// SystemConfiguration exposes enable settings as CFNumber(0 or 1), not
// strings/booleans. Reject malformed values; avoid coercions that enable proxies.
private func enabledFlag(_ value: Any?) throws -> Bool? {
    guard let value else { return nil }
    guard let number = value as? NSNumber,
          CFGetTypeID(number) == CFNumberGetTypeID(),
          number == 0 || number == 1 else {
        throw ProxySettingsFailure.invalidConfiguration
    }
    return number == 1
}

// The only acceptable existing effective proxy is the exact installed marker.
// Scoped copies may be present for ordinary system interfaces; no supplemental
// proxy policy, unknown special routing mode, enabled manual proxy, WPAD or
// competing PAC script is accepted. Inactive manual definitions are untouched.
private func compatibleProxyDictionary(
    _ config: [String: Any], ownedMarker: String? = nil, depth: Int = 0
) -> Bool {
    guard depth < 4, config.count <= 128 else { return false }
    do {
        for (key, value) in config {
            if key == pacURL {
                guard let ownedMarker, value as? String == ownedMarker else { return false }
            } else if key == pacScript {
                return false
            } else if key.hasSuffix("Enable") {
                let enabled = try enabledFlag(value) ?? false
                if enabled && !(key == pacEnable && ownedMarker != nil && config[pacURL] as? String == ownedMarker) {
                    return false
                }
            } else if key == "__SCOPED__" {
                guard let entries = value as? [String: [String: Any]], entries.count <= 64,
                      entries.values.allSatisfy({ compatibleProxyDictionary($0, ownedMarker: ownedMarker, depth: depth + 1) }) else {
                    return false
                }
            } else if key == "__SUPPLEMENTAL__" {
                guard let entries = value as? [Any], entries.isEmpty else { return false }
            } else if key.hasPrefix("__") {
                return false
            }
        }
        return true
    } catch {
        return false
    }
}

// We never retain or print full system preferences. The observation contains
// only a hash of the exact preference signature, selected service and effective
// configuration. Sorted encoding makes equivalent dictionaries deterministic.
private func observationHash(scope: String, signature: Data, config: [String: Any], effective: [String: Any]) throws -> Data {
    guard !signature.isEmpty, signature.count < 4096 else { throw ProxySettingsFailure.invalidConfiguration }
    let values: [String: Any] = [
        "scope": scope,
        "signature": signature.base64EncodedString(),
        "service": config,
        "effective": effective,
    ]
    guard JSONSerialization.isValidJSONObject(values) else { throw ProxySettingsFailure.invalidConfiguration }
    let bytes = try JSONSerialization.data(withJSONObject: values, options: [.sortedKeys])
    guard bytes.count <= 1_048_576 else { throw ProxySettingsFailure.invalidConfiguration }
    return Data(SHA256.hash(data: bytes))
}

// Also check runtime ownership after restore. A stale marker still advertised
// by the OS is not a successful recovery, even when the preference was saved.
private func containsMarker(_ value: Any, marker: String, depth: Int = 0) throws -> Bool {
    guard depth <= 8 else { throw ProxySettingsFailure.invalidConfiguration }
    if let string = value as? String { return string == marker }
    if let dictionary = value as? [String: Any] {
        guard dictionary.count <= 256 else { throw ProxySettingsFailure.invalidConfiguration }
        for child in dictionary.values {
            if try containsMarker(child, marker: marker, depth: depth + 1) { return true }
        }
    } else if let array = value as? [Any] {
        guard array.count <= 256 else { throw ProxySettingsFailure.invalidConfiguration }
        for child in array {
            if try containsMarker(child, marker: marker, depth: depth + 1) { return true }
        }
    }
    return false
}

// A transaction object is valid only inside the store's exclusive native lock.
protocol MacProxyLockedTransaction {
    func activeScope() throws -> String
    func signature() throws -> Data
    func proxyConfiguration(scope: String, requireActive: Bool) throws -> [String: Any]
    func effectiveProxyConfiguration() throws -> [String: Any]
    func saveProxyConfiguration(scope: String, value: [String: Any]) throws
    func apply() throws
}

protocol MacProxyStore {
    func withLocked<T>(_ operation: (any MacProxyLockedTransaction) throws -> T) throws -> T
}

final class MacProxySettings<Store: MacProxyStore> {
    private let store: Store
    private let verificationAttempts: Int
    private let verificationInterval: TimeInterval

    init(store: Store, verificationAttempts: Int = 25, verificationInterval: TimeInterval = 0.10) {
        self.store = store
        self.verificationAttempts = max(1, verificationAttempts)
        self.verificationInterval = max(0, verificationInterval)
    }

    private func read(_ tx: any MacProxyLockedTransaction) throws -> (MacProxyObservation, [String: Any]) {
        let scope = try tx.activeScope()
        try validateScope(scope)
        let signature = try tx.signature()
        let config = try tx.proxyConfiguration(scope: scope, requireActive: true)
        let effective = try tx.effectiveProxyConfiguration()
        // Changes in the active route are not synchronized by the preference lock.
        guard try tx.activeScope() == scope else { throw ProxySettingsFailure.scopeUnavailable }
        let direct = compatibleProxyDictionary(config) && compatibleProxyDictionary(effective)
        return (MacProxyObservation(
            scope: scope,
            fingerprint: try observationHash(scope: scope, signature: signature, config: config, effective: effective),
            directOnly: direct,
            previousPACFlagPresent: config[pacEnable] != nil
        ), config)
    }

    func inspectActive() throws -> MacProxyObservation {
        try store.withLocked { try read($0).0 }
    }

    func installIfUnchanged(_ expected: MacProxyObservation, marker: String) throws -> MacProxyInstall {
        try validateScope(expected.scope)
        try validateMarker(marker)
        // The Rust guardian's durable, exact-owner recovery record must already
        // exist before calling this method. No OS setting is silently adopted.
        let outcome: MacProxyInstall = try store.withLocked { tx in
            let (current, config) = try read(tx)
            guard expected.directOnly, current == expected else { return .changed }
            var next = config
            next[pacEnable] = NSNumber(value: 1)
            next[pacURL] = marker
            // Re-check the dynamic route immediately before commit; service
            // selection can change without taking the preference lock.
            guard try tx.activeScope() == expected.scope else { return .changed }
            try tx.saveProxyConfiguration(scope: expected.scope, value: next)
            guard try tx.activeScope() == expected.scope else { throw ProxySettingsFailure.applyUnconfirmed }
            try tx.apply()
            return .installed
        }
        if outcome == .installed {
            try verify { try activeMarkerIsOwned(scope: expected.scope, marker: marker) }
        }
        return outcome
    }

    func activeMarkerIsOwned(scope: String, marker: String) throws -> Bool {
        try validateScope(scope)
        try validateMarker(marker)
        return try store.withLocked { tx in
            guard try tx.activeScope() == scope else { return false }
            let config = try tx.proxyConfiguration(scope: scope, requireActive: true)
            let effective = try tx.effectiveProxyConfiguration()
            guard try enabledFlag(config[pacEnable]) == true,
                  config[pacURL] as? String == marker,
                  compatibleProxyDictionary(config, ownedMarker: marker),
                  try enabledFlag(effective[pacEnable]) == true,
                  effective[pacURL] as? String == marker,
                  compatibleProxyDictionary(effective, ownedMarker: marker) else { return false }
            return try tx.activeScope() == scope
        }
    }

    func restoreIfOwned(scope: String, marker: String, previousPACFlagPresent: Bool) throws -> MacProxyRestore {
        try validateScope(scope)
        try validateMarker(marker)
        let outcome: MacProxyRestore = try store.withLocked { tx in
            // Resolve the ORIGINAL service even if the active network changed.
            var config = try tx.proxyConfiguration(scope: scope, requireActive: false)
            guard config[pacURL] as? String == marker else { return .notOwned }
            let currentFlag = try enabledFlag(config[pacEnable])
            config.removeValue(forKey: pacURL)
            // If another owner changed the enabled flag or set inline PAC
            // content, preserve that new choice. Otherwise restore our exact
            // old zero/absent flag. All unrelated fields remain fresh.
            if currentFlag == true && config[pacScript] == nil {
                if previousPACFlagPresent {
                    config[pacEnable] = NSNumber(value: 0)
                } else {
                    config.removeValue(forKey: pacEnable)
                }
            }
            try tx.saveProxyConfiguration(scope: scope, value: config)
            // An inactive service only needs its exact persisted marker removed.
            // Do not publish the unrelated currently active network configuration.
            // If runtime still advertises the marker, verification must fail.
            if (try? tx.activeScope()) == scope { try tx.apply() }
            return .restored
        }
        // If the saved PAC marker disappeared but runtime still advertises it,
        // do not replay a stale preference file or drop the recovery journal.
        try verify {
            try store.withLocked { tx in
                let effective = try tx.effectiveProxyConfiguration()
                return try !containsMarker(effective, marker: marker)
            }
        }
        return outcome
    }

    private func verify(_ observation: () throws -> Bool) throws {
        for attempt in 0..<verificationAttempts {
            if try observation() { return }
            if attempt + 1 < verificationAttempts && verificationInterval > 0 {
                Thread.sleep(forTimeInterval: verificationInterval)
            }
        }
        throw ProxySettingsFailure.applyUnconfirmed
    }
}

// Deliberately has no default initializer, CLI, shell commands, credential
// extraction or AuthorizationCreate call. The future local owner consent flow
// must supply an already authorized reference valid for the whole guardian
// lifetime, including restoration. Never initialize this in a synthetic test.
final class MacNativeProxyStore: MacProxyStore {
    private let authorization: AuthorizationRef

    init(explicitOwnerAuthorization: AuthorizationRef) {
        authorization = explicitOwnerAuthorization
    }

    func withLocked<T>(_ operation: (any MacProxyLockedTransaction) throws -> T) throws -> T {
        guard let prefs = SCPreferencesCreateWithAuthorization(
            nil, "AgentLink system proxy" as CFString, nil, authorization
        ) else { throw ProxySettingsFailure.preferencesUnavailable }
        SCPreferencesSynchronize(prefs)
        guard SCPreferencesLock(prefs, false) else { throw ProxySettingsFailure.preferencesLocked(SCError()) }
        do {
            // The native preference lock is exclusive across cooperating
            // SystemConfiguration writers. Discard any uncommitted cache.
            SCPreferencesSynchronize(prefs)
            let result = try operation(NativeTransaction(prefs: prefs))
            guard SCPreferencesUnlock(prefs) else { throw ProxySettingsFailure.preferencesUnavailable }
            return result
        } catch {
            _ = SCPreferencesUnlock(prefs)
            throw error
        }
    }
}

private final class NativeTransaction: MacProxyLockedTransaction {
    private let prefs: SCPreferences
    init(prefs: SCPreferences) { self.prefs = prefs }

    func activeScope() throws -> String {
        // Read both primary families. Do not guess when divergent services,
        // VPN/policy ambiguity or no primary service is reported.
        let keys = ["State:/Network/Global/IPv4", "State:/Network/Global/IPv6"]
        guard let values = SCDynamicStoreCopyMultiple(nil, keys as CFArray, nil) as? [String: Any] else {
            throw ProxySettingsFailure.scopeUnavailable
        }
        var scopes = Set<String>()
        for key in keys {
            if let value = values[key] {
                guard let dictionary = value as? [String: Any] else { throw ProxySettingsFailure.scopeUnavailable }
                if let scope = dictionary["PrimaryService"] {
                    guard let id = scope as? String else { throw ProxySettingsFailure.scopeUnavailable }
                    try validateScope(id)
                    scopes.insert(id)
                }
            }
        }
        guard scopes.count == 1, let scope = scopes.first,
              let current = SCNetworkSetCopyCurrent(prefs),
              let services = SCNetworkSetCopyServices(current) as? [SCNetworkService],
              let service = services.first(where: {
                  (SCNetworkServiceGetServiceID($0) as String?) == scope && SCNetworkServiceGetEnabled($0)
              }),
              let interface = SCNetworkServiceGetInterface(service),
              let type = SCNetworkInterfaceGetInterfaceType(interface) as String?,
              [kSCNetworkInterfaceTypeEthernet as String, kSCNetworkInterfaceTypeIEEE80211 as String].contains(type) else {
            throw ProxySettingsFailure.scopeUnavailable
        }
        return scope
    }

    func signature() throws -> Data {
        guard let signature = SCPreferencesGetSignature(prefs) else {
            throw ProxySettingsFailure.preferencesUnavailable
        }
        return signature as Data
    }

    private func proxyProtocol(scope: String, requireActive: Bool) throws -> SCNetworkProtocol {
        try validateScope(scope)
        guard let service = SCNetworkServiceCopy(prefs, scope as CFString),
              let networkProtocol = SCNetworkServiceCopyProtocol(service, kSCNetworkProtocolTypeProxies) else {
            throw ProxySettingsFailure.scopeUnavailable
        }
        if requireActive {
            guard try activeScope() == scope,
                  SCNetworkServiceGetEnabled(service), SCNetworkProtocolGetEnabled(networkProtocol) else {
                throw ProxySettingsFailure.scopeUnavailable
            }
        }
        return networkProtocol
    }

    func proxyConfiguration(scope: String, requireActive: Bool) throws -> [String: Any] {
        let networkProtocol = try proxyProtocol(scope: scope, requireActive: requireActive)
        guard let config = SCNetworkProtocolGetConfiguration(networkProtocol) as? [String: Any] else {
            throw ProxySettingsFailure.invalidConfiguration
        }
        return config
    }

    func effectiveProxyConfiguration() throws -> [String: Any] {
        guard let config = SCDynamicStoreCopyProxies(nil) as? [String: Any] else {
            throw ProxySettingsFailure.scopeUnavailable
        }
        return config
    }

    func saveProxyConfiguration(scope: String, value: [String: Any]) throws {
        let networkProtocol = try proxyProtocol(scope: scope, requireActive: false)
        guard SCNetworkProtocolSetConfiguration(networkProtocol, value as CFDictionary),
              SCPreferencesCommitChanges(prefs) else { throw ProxySettingsFailure.updateFailed }
    }

    func apply() throws {
        guard SCPreferencesApplyChanges(prefs) else { throw ProxySettingsFailure.applyUnconfirmed }
    }
}
