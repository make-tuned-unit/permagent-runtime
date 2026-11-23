// URL canonicalisation and display helpers.
//
// The rule (spec 6.3): the original URL is stored untouched; the canonical form
// is a separate, DERIVED value in which only KNOWN tracking parameters are
// removed. Nothing else is rewritten - not the path, not the fragment, not
// parameter order, not a post id. A URL that carries a signature is not
// canonicalised at all, because removing or reordering anything can invalidate
// it; for those `canonical` returns nil ("not reliably derivable").

import Foundation

enum CaptureURL {
    /// Parameters that are tracking on every host.
    private static let trackingAnywhere: Set<String> = [
        "fbclid", "gclid", "dclid", "gbraid", "wbraid", "msclkid", "yclid",
        "igshid", "igsh", "mc_cid", "mc_eid", "_hsenc", "_hsmi", "mkt_tok",
        "twclid", "ttclid", "li_fat_id", "vero_id", "oly_enc_id", "oly_anon_id",
    ]
    /// Parameters that are tracking only on the named hosts. `si` is a share
    /// id on YouTube/Spotify but an ordinary parameter elsewhere; `t` and `s`
    /// are share markers on X but meaningful on many other sites.
    private static let trackingOnHosts: [(hosts: Set<String>, params: Set<String>)] = [
        (["youtube.com", "m.youtube.com", "music.youtube.com", "youtu.be", "open.spotify.com", "spotify.link"], ["si", "feature", "pp"]),
        (["x.com", "twitter.com", "mobile.twitter.com"], ["s", "t", "ref_src", "ref_url"]),
        (["amazon.com", "amazon.co.uk", "amazon.de", "amazon.ca"], ["tag", "ref", "ref_", "pf_rd_r", "pf_rd_p", "pd_rd_r", "pd_rd_w", "pd_rd_wg"]),
    ]
    /// A URL carrying any of these is treated as signed and left alone.
    private static let signatureParams: Set<String> = [
        "signature", "sig", "x-amz-signature", "x-amz-credential", "x-goog-signature",
        "token", "access_token", "expires", "x-amz-expires", "se", "sp",
        "x-amz-security-token", "key-pair-id", "policy",
    ]
    /// Meta/Instagram CDN links are signed by this pair together.
    private static func isMetaSigned(_ names: Set<String>) -> Bool { names.contains("oh") && names.contains("oe") }

    /// `https` or `http` with a host. Nothing else is a capturable URL.
    static func parse(_ string: String) -> URL? {
        let trimmed = string.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.count <= CapturePayloadLimits.maxURLLength,
              let comps = URLComponents(string: trimmed),
              let scheme = comps.scheme?.lowercased(), scheme == "http" || scheme == "https",
              let host = comps.host, !host.isEmpty, let url = comps.url
        else { return nil }
        return url
    }

    static func displayHost(_ string: String) -> String? {
        guard let host = URLComponents(string: string)?.host?.lowercased(), !host.isEmpty else { return nil }
        return host.hasPrefix("www.") ? String(host.dropFirst(4)) : host
    }

    /// The derived canonical form, or nil when it cannot be derived reliably.
    static func canonical(_ original: String) -> String? {
        guard var comps = URLComponents(string: original.trimmingCharacters(in: .whitespacesAndNewlines)),
              let scheme = comps.scheme?.lowercased(), scheme == "http" || scheme == "https",
              let host = comps.host?.lowercased(), !host.isEmpty
        else { return nil }
        // Work on the ENCODED items: names are compared decoded, but kept items
        // are written back byte-for-byte, so `%2B` stays `%2B` and `a=` stays `a=`.
        let items = comps.percentEncodedQueryItems ?? []
        let names = Set(items.map { ($0.name.removingPercentEncoding ?? $0.name).lowercased() })
        if !names.isDisjoint(with: signatureParams) || isMetaSigned(names) { return nil }

        let bareHost = host.hasPrefix("www.") ? String(host.dropFirst(4)) : host
        let hostSpecific = trackingOnHosts.first { $0.hosts.contains(bareHost) }?.params ?? []
        let kept = items.filter { item in
            let name = (item.name.removingPercentEncoding ?? item.name).lowercased()
            if name.hasPrefix("utm_") { return false }
            if trackingAnywhere.contains(name) { return false }
            if hostSpecific.contains(name) { return false }
            return true
        }
        comps.scheme = scheme
        comps.host = host
        // Only touch the query when something was actually removed; otherwise
        // the original query (even a bare "?") passes through untouched.
        if kept.count != items.count {
            comps.percentEncodedQueryItems = kept.isEmpty ? nil : kept
        }
        return comps.url?.absoluteString
    }

    /// A stable identity for "the same post", for later duplicate LINKING (never
    /// for discarding a capture). Instagram posts/reels/IGTV and YouTube videos
    /// are recognised; everything else falls back to the canonical URL.
    static func sourceKey(_ original: String) -> String? {
        guard let comps = URLComponents(string: original), let host = comps.host?.lowercased() else {
            return canonical(original)
        }
        let h = host.hasPrefix("www.") ? String(host.dropFirst(4)) : host
        let parts = comps.path.split(separator: "/").map(String.init)
        if h == "instagram.com" || h.hasSuffix(".instagram.com") {
            // /p/<id>/, /reel/<id>/, /reels/<id>/, /tv/<id>/, also /<user>/p/<id>/
            for (i, p) in parts.enumerated() where ["p", "reel", "reels", "tv"].contains(p) && i + 1 < parts.count {
                return "instagram:\(p == "reels" ? "reel" : p):\(parts[i + 1])"
            }
        }
        if h == "youtu.be", let id = parts.first { return "youtube:\(id)" }
        if h == "youtube.com" || h.hasSuffix(".youtube.com"),
           let v = comps.queryItems?.first(where: { $0.name == "v" })?.value, !v.isEmpty {
            return "youtube:\(v)"
        }
        return canonical(original)
    }
}
