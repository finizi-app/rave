package se.sensnology.rave.core

import java.net.URL
import java.util.Locale

/** Manual redirect handling for requests that carry the WebView's cookies. */
object HttpRedirect {
    const val MAX = 5

    private fun port(url: URL): Int = when {
        url.port != -1 -> url.port
        url.protocol.equals("https", ignoreCase = true) -> 443
        else -> 80
    }

    /** Scheme, host and effective port match. */
    fun sameOrigin(a: URL, b: URL): Boolean =
        a.protocol.equals(b.protocol, ignoreCase = true) &&
            a.host.equals(b.host, ignoreCase = true) &&
            port(a) == port(b)

    /** The next http(s) URL for a redirect Location, or null when it is missing or not http(s). */
    fun next(current: URL, location: String?): URL? {
        if (location.isNullOrBlank()) return null
        val next = try {
            URL(current, location.trim())
        } catch (_: Exception) {
            return null
        }
        val scheme = next.protocol.lowercase(Locale.ROOT)
        return if (scheme == "http" || scheme == "https") next else null
    }

    /** Whether a redirect response should be followed. */
    fun isRedirect(code: Int): Boolean = code == 301 || code == 302 || code == 303 || code == 307 || code == 308
}
