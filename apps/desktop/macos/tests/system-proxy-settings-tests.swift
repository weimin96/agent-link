import Foundation
import SystemConfiguration

// Every transaction test uses this isolated memory store. Do not import or
// initialize MacNativeProxyStore here: it deliberately requires a real owner
// authorization and alters the active configuration only in a future guardian.
private let first = "11111111-1111-4111-8111-111111111111"
private let second = "22222222-2222-4222-8222-222222222222"
private let marker = "http://127.0.0.1:31415/agentlink-" + String(repeating: "a", count: 48) + ".pac"
private let otherMarker = "http://127.0.0.1:31416/agentlink-" + String(repeating: "b", count: 48) + ".pac"
private let flag = "ProxyAutoConfigEnable"
private let url = "ProxyAutoConfigURLString"
private let script = "ProxyAutoConfigJavaScript"

private struct TestFailure: Error, CustomStringConvertible {
    let description: String
}
private func expect(_ value: @autoclosure () throws -> Bool, _ message: String = "assertion failed") throws {
    if try !value() { throw TestFailure(description: message) }
}
private func expectError(_ expected: ProxySettingsFailure, _ operation: () throws -> Void) throws {
    do { try operation(); throw TestFailure(description: "expected \(expected)") }
    catch let error as ProxySettingsFailure { try expect(error == expected, "unexpected failure \(error)") }
}

private final class MemoryStore: MacProxyStore, @unchecked Sendable {
    private let lock = NSLock()
    private var lockHeld = false
    private var revision = 1
    private var scope = first
    private var configs: [String: [String: Any]]
    private var effective: [String: Any]
    private(set) var saves = 0
    private(set) var applies = 0
    private var failNextApply = false
    private var suppressNextApply = false
    private var switchAfterNextCommit = false

    init(_ original: [String: Any] = [:], effective: [String: Any]? = nil) {
        configs = [first: original, second: ["HTTPEnable": 0, "ExceptionsList": ["other.invalid"]]]
        self.effective = effective ?? original
    }
    func withLocked<T>(_ operation: (any MacProxyLockedTransaction) throws -> T) throws -> T {
        lock.lock()
        lockHeld = true
        defer { lockHeld = false; lock.unlock() }
        return try operation(Transaction(self))
    }
    var settings: MacProxySettings<MemoryStore> {
        MacProxySettings(store: self, verificationAttempts: 2, verificationInterval: 0)
    }
    func externalMutation(_ id: String = first, update: (inout [String: Any]) -> Void, publish: Bool = true) {
        lock.lock(); defer { lock.unlock() }
        update(&configs[id, default: [:]])
        revision += 1
        if publish && scope == id { effective = configs[id, default: [:]] }
    }
    func route(_ target: String) {
        lock.lock(); defer { lock.unlock() }
        scope = target
        effective = configs[target, default: [:]]
    }
    func externalEffective(_ next: [String: Any]) {
        lock.lock(); defer { lock.unlock() }
        effective = next
    }
    func nextApplyFails() {
        lock.lock(); defer { lock.unlock() }
        failNextApply = true
    }
    func nextApplyStalls() {
        lock.lock(); defer { lock.unlock() }
        suppressNextApply = true
    }
    func nextCommitSwitchesRoute() {
        lock.lock(); defer { lock.unlock() }
        switchAfterNextCommit = true
    }
    func config(_ target: String = first) -> [String: Any] {
        lock.lock(); defer { lock.unlock() }
        return configs[target, default: [:]]
    }

    private final class Transaction: MacProxyLockedTransaction {
        private unowned let store: MemoryStore
        init(_ store: MemoryStore) { self.store = store }
        func activeScope() throws -> String { precondition(store.lockHeld); return store.scope }
        func signature() throws -> Data { precondition(store.lockHeld); return Data(String(store.revision).utf8) }
        func proxyConfiguration(scope: String, requireActive: Bool) throws -> [String: Any] {
            precondition(store.lockHeld)
            guard (!requireActive || scope == store.scope), let config = store.configs[scope] else {
                throw ProxySettingsFailure.scopeUnavailable
            }
            return config
        }
        func effectiveProxyConfiguration() throws -> [String: Any] {
            precondition(store.lockHeld)
            return store.effective
        }
        func saveProxyConfiguration(scope: String, value: [String: Any]) throws {
            precondition(store.lockHeld && store.configs[scope] != nil)
            store.configs[scope] = value
            store.revision += 1
            store.saves += 1
            if store.switchAfterNextCommit {
                store.switchAfterNextCommit = false
                store.scope = second
                store.effective = store.configs[second, default: [:]]
            }
        }
        func apply() throws {
            precondition(store.lockHeld)
            store.applies += 1
            if store.failNextApply {
                store.failNextApply = false
                throw ProxySettingsFailure.applyUnconfirmed
            }
            if store.suppressNextApply {
                store.suppressNextApply = false
                return
            }
            store.effective = store.configs[store.scope, default: [:]]
        }
    }
}

private final class ConcurrentReceipts: @unchecked Sendable {
    private let lock = NSLock()
    private var receipts: [MacProxyInstall] = []
    private var errors = 0
    func record(_ result: Result<MacProxyInstall, Error>) {
        lock.lock(); defer { lock.unlock() }
        switch result { case .success(let value): receipts.append(value); case .failure: errors += 1 }
    }
    func counts() -> (installed: Int, changed: Int, errors: Int) {
        lock.lock(); defer { lock.unlock() }
        return (receipts.filter { $0 == .installed }.count, receipts.filter { $0 == .changed }.count, errors)
    }
}

@main struct ProxySettingsTests {
    static func main() throws {
        var count = 0
        func test(_ name: String, _ body: () throws -> Void) throws {
            try body()
            count += 1
            print("PASS \(name)")
        }

        try test("exact marker validation and direct-only guard") {
            let store = MemoryStore()
            let observation = try store.settings.inspectActive()
            try expect(observation.directOnly && !observation.previousPACFlagPresent)
            for invalid in [
                "https://127.0.0.1:31415/agentlink-" + String(repeating: "a", count: 48) + ".pac",
                marker.replacingOccurrences(of: "127.0.0.1", with: "127.0.0.2"),
                marker.replacingOccurrences(of: "31415", with: "031415"),
                marker.replacingOccurrences(of: "31415", with: "0"),
                marker.replacingOccurrences(of: "31415", with: "65536"),
                marker + "?secret=anything", marker + "#x", marker.uppercased(),
            ] {
                try expectError(.invalidMarker) { _ = try store.settings.installIfUnchanged(observation, marker: invalid) }
            }
            try expect(store.saves == 0)
            try expectError(.scopeUnavailable) { _ = try store.settings.restoreIfOwned(scope: "../Preferences", marker: marker, previousPACFlagPresent: false) }
        }

        try test("all competing stored/effective proxy modes fail closed") {
            let conflicts: [[String: Any]] = [
                ["HTTPEnable": 1], ["HTTPSEnable": 1], ["SOCKSEnable": 1],
                ["FTPEnable": 1], ["ProxyAutoDiscoveryEnable": 1], [flag: 1],
                [flag: 0, url: "https://existing.invalid/proxy.pac"], [script: "existing PAC"],
                ["UnknownModeEnable": 1], ["HTTPEnable": "0"], ["HTTPEnable": true],
                ["__SUPPLEMENTAL__": [["HTTPEnable": 1]]],
                ["__SCOPED__": ["en0": ["SOCKSEnable": 1]]],
                ["__UNKNOWN__": [:] as [String: Any]],
            ]
            for conflict in conflicts {
                for store in [MemoryStore(conflict), MemoryStore([:], effective: conflict)] {
                    let before = try store.settings.inspectActive()
                    try expect(!before.directOnly)
                    try expect(try store.settings.installIfUnchanged(before, marker: marker) == .changed)
                    try expect(store.saves == 0 && store.applies == 0)
                }
            }
        }

        try test("commit exact fields and restore absent/zero flag, preserving other services") {
            for wasPresent in [false, true] {
                var original: [String: Any] = ["HTTPEnable": 0, "HTTPProxy": "inactive.invalid", "HTTPPort": 3128, "ExceptionsList": ["*.local"]]
                if wasPresent { original[flag] = 0 }
                let store = MemoryStore(original, effective: ["HTTPEnable": 0, "__SCOPED__": ["en0": ["HTTPEnable": 0]]])
                let sibling = store.config(second)
                let before = try store.settings.inspectActive()
                try expect(before.directOnly && before.previousPACFlagPresent == wasPresent && before.fingerprint.count == 32)
                try expect(try store.settings.installIfUnchanged(before, marker: marker) == .installed)
                try expect(try store.settings.activeMarkerIsOwned(scope: first, marker: marker))
                try expect(store.config()[url] as? String == marker)
                try expect((store.config()[flag] as? NSNumber) == 1)
                try expect(NSDictionary(dictionary: store.config(second)).isEqual(to: sibling))
                try expect(try store.settings.restoreIfOwned(scope: first, marker: marker, previousPACFlagPresent: wasPresent) == .restored)
                try expect(NSDictionary(dictionary: store.config()).isEqual(to: original))
                try expect(store.saves == 2 && store.applies == 2)
            }
        }

        try test("stale signature, effective proxy, and route refuse CAS without writes") {
            let store = MemoryStore()
            let before = try store.settings.inspectActive()
            store.externalMutation { $0["ExceptionsList"] = ["new.invalid"] }
            try expect(try store.settings.installIfUnchanged(before, marker: marker) == .changed)
            let fresh = try store.settings.inspectActive()
            store.externalEffective(["ProxyAutoDiscoveryEnable": 1])
            try expect(try store.settings.installIfUnchanged(fresh, marker: marker) == .changed)
            store.route(second)
            try expect(try store.settings.installIfUnchanged(fresh, marker: marker) == .changed)
            try expect(store.saves == 0)
        }

        try test("restore original service after route change; no new scope write") {
            let store = MemoryStore(["HTTPEnable": 0])
            let before = try store.settings.inspectActive()
            try expect(try store.settings.installIfUnchanged(before, marker: marker) == .installed)
            let other = store.config(second)
            store.route(second)
            try expect(try !store.settings.activeMarkerIsOwned(scope: first, marker: marker))
            try expect(try store.settings.restoreIfOwned(scope: first, marker: marker, previousPACFlagPresent: false) == .restored)
            try expect(store.config()[url] == nil)
            try expect(NSDictionary(dictionary: store.config(second)).isEqual(to: other))
            try expect(store.applies == 1, "must not publish a different active network")
        }

        try test("dynamic route switches between commit/apply; lease can restore old scope") {
            let store = MemoryStore()
            let before = try store.settings.inspectActive()
            store.nextCommitSwitchesRoute()
            try expectError(.applyUnconfirmed) { _ = try store.settings.installIfUnchanged(before, marker: marker) }
            try expect(store.config()[url] as? String == marker)
            try expect(store.applies == 0)
            try expect(try store.settings.restoreIfOwned(scope: first, marker: marker, previousPACFlagPresent: false) == .restored)
            try expect(store.config()[url] == nil)
            try expect(store.applies == 0)
        }

        try test("revoke exact marker, retain newly unrelated manual proxy") {
            let store = MemoryStore()
            let before = try store.settings.inspectActive()
            try expect(try store.settings.installIfUnchanged(before, marker: marker) == .installed)
            store.externalMutation { $0["HTTPEnable"] = 1; $0["HTTPProxy"] = "new.invalid" }
            try expect(try !store.settings.activeMarkerIsOwned(scope: first, marker: marker))
            try expect(try store.settings.restoreIfOwned(scope: first, marker: marker, previousPACFlagPresent: false) == .restored)
            try expect((store.config()["HTTPEnable"] as? NSNumber) == 1 && store.config()["HTTPProxy"] as? String == "new.invalid")
            try expect(store.config()[url] == nil && store.config()[flag] == nil)
        }

        try test("do not overwrite replacement PAC owner") {
            let store = MemoryStore()
            let before = try store.settings.inspectActive()
            try expect(try store.settings.installIfUnchanged(before, marker: marker) == .installed)
            store.externalMutation { $0[url] = otherMarker }
            let writes = store.saves
            try expect(try store.settings.restoreIfOwned(scope: first, marker: marker, previousPACFlagPresent: false) == .notOwned)
            try expect(store.saves == writes && store.config()[url] as? String == otherMarker)
        }

        try test("respect a user's new disabled flag or inline PAC script") {
            let disabled = MemoryStore()
            let before = try disabled.settings.inspectActive()
            _ = try disabled.settings.installIfUnchanged(before, marker: marker)
            disabled.externalMutation { $0[flag] = 0 }
            _ = try disabled.settings.restoreIfOwned(scope: first, marker: marker, previousPACFlagPresent: false)
            try expect((disabled.config()[flag] as? NSNumber) == 0 && disabled.config()[url] == nil)
            let inline = MemoryStore()
            _ = try inline.settings.installIfUnchanged(inline.settings.inspectActive(), marker: marker)
            inline.externalMutation { $0[script] = "readable synthetic inline PAC" }
            _ = try inline.settings.restoreIfOwned(scope: first, marker: marker, previousPACFlagPresent: false)
            try expect((inline.config()[flag] as? NSNumber) == 1 && inline.config()[script] != nil && inline.config()[url] == nil)
        }

        try test("apply error remains unresolved until exact marker restoration") {
            let store = MemoryStore()
            let before = try store.settings.inspectActive()
            store.nextApplyFails()
            try expectError(.applyUnconfirmed) { _ = try store.settings.installIfUnchanged(before, marker: marker) }
            try expect(store.config()[url] as? String == marker)
            try expect(try store.settings.restoreIfOwned(scope: first, marker: marker, previousPACFlagPresent: false) == .restored)
            try expect(store.config()[url] == nil)
        }

        try test("never confirm stale runtime even after durable preference restoration") {
            let store = MemoryStore()
            _ = try store.settings.installIfUnchanged(store.settings.inspectActive(), marker: marker)
            store.nextApplyStalls()
            try expectError(.applyUnconfirmed) { _ = try store.settings.restoreIfOwned(scope: first, marker: marker, previousPACFlagPresent: false) }
            try expect(store.config()[url] == nil)
            // Retry must not replay or overwrite newer preferences, including
            // a marker reported only in a runtime scoped dictionary.
            store.externalEffective(["__SCOPED__": ["en0": [flag: 1, url: marker]]])
            let writes = store.saves
            try expectError(.applyUnconfirmed) { _ = try store.settings.restoreIfOwned(scope: first, marker: marker, previousPACFlagPresent: false) }
            try expect(store.saves == writes)
            store.externalEffective(["HTTPEnable": 0])
            try expect(try store.settings.restoreIfOwned(scope: first, marker: marker, previousPACFlagPresent: false) == .notOwned)
            try expect(store.saves == writes)
        }

        try test("actual OS receipt required before declaring installed") {
            let store = MemoryStore()
            store.nextApplyStalls()
            try expectError(.applyUnconfirmed) { _ = try store.settings.installIfUnchanged(store.settings.inspectActive(), marker: marker) }
            try expect(store.config()[url] as? String == marker)
            _ = try store.settings.restoreIfOwned(scope: first, marker: marker, previousPACFlagPresent: false)
            try expect(store.config()[url] == nil)
        }

        try test("eight concurrent contenders share one CAS winner") {
            let store = MemoryStore()
            let before = try store.settings.inspectActive()
            let results = ConcurrentReceipts()
            let group = DispatchGroup()
            for _ in 0..<8 {
                DispatchQueue.global().async(group: group) {
                    results.record(Result { try store.settings.installIfUnchanged(before, marker: marker) })
                }
            }
            group.wait()
            let result = results.counts()
            try expect(result.installed == 1 && result.changed == 7 && result.errors == 0)
            try expect(store.saves == 1 && store.applies == 1)
            _ = try store.settings.restoreIfOwned(scope: first, marker: marker, previousPACFlagPresent: false)
        }

        print("\(count) private memory transaction tests passed; native active configuration NOT accessed.")
    }
}
