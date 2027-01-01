// Deliberately no DNS resolution, address expansion, CIDR, wildcard, or
// alternate DIRECT fallback for an approved remote service. Old PAC engines
// support this ES3 subset. Values are inserted by the native scoped generator.
var approved = __APPROVED_SERVICES__;
var localProxy = __LOCAL_PROXY__;
function FindProxyForURL(url, host) {
    var match = /^(https?):\/\/([^\/?#]+)(?:[\/?#]|$)/i.exec(url);
    if (!match) return "DIRECT";
    var authority = match[2], pieces, name, port;
    if (authority.charAt(0) === "[") {
        pieces = /^\[([0-9a-f:]+)\](?::([0-9]+))?$/i.exec(authority);
    } else {
        pieces = /^([a-z0-9.-]+)(?::([0-9]+))?$/i.exec(authority);
    }
    if (!pieces) return "DIRECT";
    name = pieces[1].toLowerCase().replace(/\.$/, "");
    port = pieces[2] === undefined ? (match[1].toLowerCase() === "https" ? 443 : 80) : Number(pieces[2]);
    if (port < 1 || port > 65535) return "DIRECT";
    // Never trust a mismatched host argument, even on a custom PAC engine.
    host = String(host).toLowerCase().replace(/^\[|\]$/g, "").replace(/\.$/, "");
    if (host !== name) return "DIRECT";
    for (var i = 0; i < approved.length; i++) {
        if (approved[i][0] === name && approved[i][1] === port) return localProxy;
    }
    return "DIRECT";
}
