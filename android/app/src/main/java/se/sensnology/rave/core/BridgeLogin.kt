package se.sensnology.rave.core

import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import java.net.URI
import java.net.URLDecoder
import java.util.Locale

/**
 * A chat bridge's `cookies` login step, signed in to in the app (see BridgeLoginActivity): the
 * page sends the step's field spec, the app opens the network's sign-in page, picks the fields
 * out of the cookies, localStorage, request headers and the step's `extract_js`, and hands them
 * back to the page. Pure logic, unit-tested; nothing here is ever logged.
 */
object BridgeLogin {
    const val MAX_URL = 2048
    const val MAX_USER_AGENT = 512
    const val MAX_FIELDS = 32
    const val MAX_SOURCES = 8
    const val MAX_NAME = 200
    const val MAX_PATTERN = 1000
    const val MAX_EXTRACT_JS = 32 * 1024
    const val MAX_VALUE = 64 * 1024

    /** Where a field's value comes from: `cookie`, `local_storage`, `request_header`, `request_body`, `special`. */
    data class Source(val type: String, val name: String, val cookieDomain: String?, val urlRegex: String?)

    data class Field(val id: String, val required: Boolean, val pattern: String?, val sources: List<Source>)

    /** The page's `bridge-login` message, checked. */
    data class Request(
        val id: String,
        val network: String,
        val name: String,
        val url: String,
        val userAgent: String?,
        val fields: List<Field>,
        val extractJs: String?,
    ) {
        /** The sign-in page's host. */
        val host: String get() = URI(url).host.lowercase(Locale.ROOT)

        fun toJson(): String = JSONObject()
            .put("id", id).put("network", network).put("name", name).put("url", url)
            .put("user_agent", userAgent ?: JSONObject.NULL)
            .put("extract_js", extractJs ?: JSONObject.NULL)
            .put(
                "fields",
                JSONArray().apply {
                    fields.forEach { f ->
                        put(
                            JSONObject().put("id", f.id).put("required", f.required).put("pattern", f.pattern ?: JSONObject.NULL)
                                .put(
                                    "sources",
                                    JSONArray().apply {
                                        f.sources.forEach { s ->
                                            put(
                                                JSONObject().put("type", s.type).put("name", s.name)
                                                    .put("cookie_domain", s.cookieDomain ?: JSONObject.NULL)
                                                    .put("request_url_regex", s.urlRegex ?: JSONObject.NULL),
                                            )
                                        }
                                    },
                                ),
                        )
                    }
                },
            )
            .toString()
    }

    private val ID = Regex("^[A-Za-z0-9._:-]{1,100}$")
    private val NETWORK = Regex("^[a-z0-9._-]{1,64}$")
    private val HOST = Regex("^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$")

    /**
     * The sites each known network signs in on (a host or its subdomains).
     * Server-supplied cookie domains, request URLs and scripts are only read
     * from these; an unknown network is shown to the user for confirmation
     * and then limited to its sign-in host.
     */
    private val NETWORK_HOSTS: Map<String, List<String>> = mapOf(
        "slack" to listOf("slack.com"),
        "linkedin" to listOf("linkedin.com"),
        "facebook" to listOf("facebook.com", "messenger.com"),
        "messenger" to listOf("messenger.com", "facebook.com"),
        "instagram" to listOf("instagram.com", "facebook.com"),
        "meta" to listOf("facebook.com", "messenger.com", "instagram.com"),
        "gmessages" to listOf("messages.google.com", "google.com"),
        "googlechat" to listOf("chat.google.com", "google.com"),
        "twitter" to listOf("x.com", "twitter.com"),
        "bluesky" to listOf("bsky.app", "bsky.social"),
        "whatsapp" to listOf("web.whatsapp.com", "whatsapp.com"),
        "telegram" to listOf("web.telegram.org", "telegram.org"),
        "signal" to listOf("signal.org"),
    )

    /** The built-in hosts for a network, or null when it is unknown and the user must confirm. */
    fun knownHosts(network: String): List<String>? = NETWORK_HOSTS[network.lowercase(Locale.ROOT)]

    /** Whether [host] is one of the allowed hosts or below one of them. */
    fun hostAllowed(host: String, allowedHosts: List<String>): Boolean {
        val h = host.lowercase(Locale.ROOT)
        return allowedHosts.any { domainMatches(h, it) }
    }

    /** The hosts allowed for a request when the user has not overridden them. */
    fun effectiveHosts(req: Request): List<String> = knownHosts(req.network) ?: listOf(req.host)

    private fun JSONObject.str(key: String): String? =
        if (has(key) && !isNull(key)) (opt(key) as? String) else null

    private fun clean(s: String?, max: Int): String? =
        s?.takeIf { it.length <= max && it.none { c -> c.isISOControl() } }

    /** An https URL with a host and no user info, or null. */
    /**
     * A desktop Chrome user agent with the WebView's own Chrome version, for
     * steps that name none: sites like Slack send a phone browser to their
     * app's store page instead of the sign-in, and the bridge itself signs
     * in as a desktop browser.
     */
    fun desktopUserAgent(webViewUserAgent: String): String {
        val version = Regex("""Chrome/([0-9.]+)""").find(webViewUserAgent)?.groupValues?.get(1) ?: "131.0.0.0"
        return "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/$version Safari/537.36"
    }

    fun httpsUrl(url: String?): String? {
        if (url == null || url.length > MAX_URL || url.any { it.isWhitespace() || it.isISOControl() }) return null
        val uri = try {
            URI(url)
        } catch (_: Exception) {
            return null
        }
        if (!uri.scheme.equals("https", ignoreCase = true) || uri.rawUserInfo != null) return null
        val host = uri.host?.lowercase(Locale.ROOT) ?: return null
        return if (HOST.matches(host)) url else null
    }

    /**
     * The host of the page being shown, for the top bar (the user must see
     * which site they type into: the bridge chooses the page), or null when
     * it is not an https page.
     */
    fun shownHost(url: String?): String? = httpsUrl(url)?.let { URI(it).host?.lowercase(Locale.ROOT) }

    /** The status line: the page's host first, then what is happening (the hint, or fields found). */
    fun statusLine(host: String?, text: String): String = if (host == null) text else "$host · $text"

    /** A cookie domain (`slack.com`, `.slack.com`) as a bare host, or null when not a plain host name. */
    fun domain(d: String?): String? {
        val h = d?.trim()?.trimStart('.')?.lowercase(Locale.ROOT) ?: return null
        return h.takeIf { it.length <= 253 && HOST.matches(it) }
    }

    /** Whether [host] is [domain] or below it. */
    fun domainMatches(host: String, domain: String): Boolean {
        val h = host.lowercase(Locale.ROOT)
        val d = domain.lowercase(Locale.ROOT).trimStart('.')
        return h == d || h.endsWith(".$d")
    }

    /** The page's message as a request, or null when anything is off (only https, bounded sizes). */
    fun parse(o: JSONObject): Request? = try {
        parseOrThrow(o)
    } catch (_: JSONException) {
        null
    } catch (_: IllegalArgumentException) {
        null
    }

    private fun parseOrThrow(o: JSONObject): Request? {
        val id = o.str("id")?.takeIf { ID.matches(it) } ?: return null
        val network = o.str("network")?.lowercase(Locale.ROOT)?.takeIf { NETWORK.matches(it) } ?: return null
        val name = clean(o.str("name"), 100)?.trim()?.takeIf { it.isNotEmpty() } ?: network
        val url = httpsUrl(o.str("url")) ?: return null
        val ua = o.str("user_agent")?.trim()?.takeIf { it.isNotEmpty() }?.let { clean(it, MAX_USER_AGENT) ?: return null }
        val js = o.str("extract_js")?.takeIf { it.isNotBlank() }?.let { if (it.length > MAX_EXTRACT_JS) return null else it }
        val list = o.optJSONArray("fields") ?: return null
        if (list.length() == 0 || list.length() > MAX_FIELDS) return null
        val fields = ArrayList<Field>()
        val seen = HashSet<String>()
        for (i in 0 until list.length()) {
            val f = list.optJSONObject(i) ?: return null
            val fid = f.str("id")?.takeIf { ID.matches(it) && seen.add(it) } ?: return null
            val pattern = f.str("pattern")?.takeIf { it.isNotEmpty() }?.let { if (it.length > MAX_PATTERN) return null else it }
            val srcs = f.optJSONArray("sources") ?: JSONArray()
            if (srcs.length() > MAX_SOURCES) return null
            val sources = ArrayList<Source>()
            for (j in 0 until srcs.length()) {
                val s = srcs.optJSONObject(j) ?: return null
                val type = s.str("type")?.takeIf { NETWORK.matches(it) } ?: return null
                val sname = clean(s.str("name"), MAX_NAME)?.takeIf { it.isNotEmpty() } ?: return null
                val rawDomain = s.str("cookie_domain")?.takeIf { it.isNotBlank() }
                val cd = rawDomain?.let { domain(it) ?: return null }
                val rx = s.str("request_url_regex")?.takeIf { it.isNotEmpty() }?.let { if (it.length > MAX_PATTERN) return null else it }
                sources.add(Source(type, sname, cd, rx))
            }
            fields.add(Field(fid, f.optBoolean("required", false), pattern, sources))
        }
        return Request(id, network, name, url, ua, fields, js)
    }

    /** A request back from its [Request.toJson] (the intent extra), or null. */
    fun fromJson(json: String?): Request? = try {
        json?.let { parse(JSONObject(it)) }
    } catch (_: JSONException) {
        null
    }

    /** The value of cookie [name] in a `Cookie` header (`a=1; b=2`), as stored (not decoded). */
    fun cookieValue(header: String?, name: String): String? {
        if (header.isNullOrEmpty()) return null
        for (part in header.split(';')) {
            val eq = part.indexOf('=')
            if (eq <= 0) continue
            if (part.substring(0, eq).trim() == name) return part.substring(eq + 1).trim().takeIf { it.isNotEmpty() }
        }
        return null
    }

    /** The cookie names in a `Cookie` header. */
    fun cookieNames(header: String?): List<String> =
        header?.split(';')?.mapNotNull { p -> p.indexOf('=').takeIf { it > 0 }?.let { p.substring(0, it).trim() } }.orEmpty()

    /** URLs to ask CookieManager for a cookie source: its domain (else the sign-in host), then the current page below it. */
    fun cookieUrls(source: Source, signInHost: String, pageUrl: String?, allowedHosts: List<String> = listOf(signInHost)): List<String> {
        val d = source.cookieDomain ?: signInHost
        if (!hostAllowed(d, allowedHosts)) return emptyList()
        val out = mutableListOf("https://$d/")
        val page = httpsUrl(pageUrl)
        if (page != null) {
            val host = URI(page).host.lowercase(Locale.ROOT)
            if (hostAllowed(host, allowedHosts) && domainMatches(host, d) && host != d) out.add(page)
        }
        return out
    }

    private fun regex(pattern: String): Regex? = try {
        Regex(pattern)
    } catch (_: IllegalArgumentException) {
        null
    }

    /** Whether [value] fits the field's pattern (found anywhere, as the web app's RegExp.test). */
    fun valueOk(field: Field, value: String): Boolean {
        val p = field.pattern ?: return true
        val rx = regex(p) ?: return true
        return rx.containsMatchIn(value)
    }

    private val SLACK_TOKEN = Regex("xox[a-z]-[^\\s\"';,]+")

    /**
     * The value to send, the same rule as the web app's `fieldValueFor`: as given when it fits
     * the pattern, else URL-decoded when that fits (a `d` cookie is stored `xoxd-…%2F…`), else a
     * single Slack token out of a longer text.
     */
    fun normalise(field: Field, value: String): String {
        if (value.isEmpty() || valueOk(field, value)) return value
        val decoded = try {
            URLDecoder.decode(value.replace("+", "%2B"), "UTF-8")
        } catch (_: IllegalArgumentException) {
            null
        }
        if (decoded != null && decoded != value && valueOk(field, decoded)) return decoded
        val tokens = SLACK_TOKEN.findAll(value).map { it.value }.toList()
        if (tokens.size == 1 && valueOk(field, tokens[0])) return tokens[0]
        return value
    }

    /** What the sign-in page offers right now, gathered by the activity. */
    data class Seen(
        /** Cookie header per URL asked (see [cookieUrls]). */
        val cookies: (String) -> String?,
        /** localStorage values of the current page, by key. */
        val localStorage: Map<String, String> = emptyMap(),
        /** The `extract_js` result so far, by field id. */
        val extracted: Map<String, String> = emptyMap(),
        /** Request headers seen (lower-case name → value per request URL), newest last. */
        val headers: List<Pair<String, Map<String, String>>> = emptyList(),
        val pageUrl: String? = null,
        val userAgent: String? = null,
        /** Hosts allowed for this sign-in (from the built-in table or the user's confirmation). */
        val allowedHosts: List<String> = emptyList(),
    )

    private fun bounded(v: String?): String? = v?.takeIf { it.isNotEmpty() && it.length <= MAX_VALUE }

    /** One field's raw value from what was seen, or null. */
    fun valueFor(req: Request, field: Field, seen: Seen): String? {
        val hosts = seen.allowedHosts.ifEmpty { effectiveHosts(req) }
        bounded(seen.extracted[field.id])?.let { return it }
        for (s in field.sources) {
            val v = when (s.type) {
                "cookie" -> cookieUrls(s, req.host, seen.pageUrl, hosts).firstNotNullOfOrNull { cookieValue(seen.cookies(it), s.name) }
                "local_storage" -> seen.localStorage[s.name]
                "request_header" -> headerValue(req, s, seen, hosts)
                else -> null // request_body and special: only through extract_js
            }
            bounded(v)?.let { return it }
        }
        return null
    }

    private fun headerValue(req: Request, s: Source, seen: Seen, allowedHosts: List<String>): String? {
        val name = s.name.lowercase(Locale.ROOT)
        val rx = s.urlRegex?.let { regex(it) }
        for ((url, headers) in seen.headers.asReversed()) {
            val host = Origin.of(url)?.host ?: continue
            if (!hostAllowed(host, allowedHosts)) continue
            if (s.urlRegex != null && (rx == null || !rx.containsMatchIn(url))) continue
            // The WebView does not show the Cookie header to the app: the cookies for that URL.
            val v = when (name) {
                "cookie" -> seen.cookies(url)
                "user-agent" -> headers[name] ?: seen.userAgent
                else -> headers[name]
            }
            if (!v.isNullOrEmpty()) return v
        }
        if (name == "user-agent") return seen.userAgent
        return null
    }

    /** Every field found, raw (the page normalises as for a paste). */
    fun collect(req: Request, seen: Seen): Map<String, String> {
        val out = LinkedHashMap<String, String>()
        for (f in req.fields) valueFor(req, f, seen)?.let { out[f.id] = it }
        return out
    }

    /** Whether every required field has a value that fits (there is at least one required field). */
    fun isComplete(req: Request, values: Map<String, String>): Boolean {
        val required = req.fields.filter { it.required }
        return required.isNotEmpty() && required.all { f -> values[f.id]?.let { valueOk(f, normalise(f, it)) } == true }
    }

    /** The localStorage keys the fields read. */
    fun localStorageKeys(req: Request): List<String> =
        req.fields.flatMap { f -> f.sources.filter { it.type == "local_storage" }.map { it.name } }.distinct()

    /** Whether any field needs request headers (watched in shouldInterceptRequest). */
    fun wantsHeaders(req: Request): Boolean = req.fields.any { f -> f.sources.any { it.type == "request_header" } }

    /**
     * Whether the step's scripts may run on [pageUrl]: only on https pages of
     * one of the network's allowed hosts. Unknown networks use the host the
     * user confirmed.
     */
    fun scriptAllowed(req: Request, pageUrl: String?, allowedHosts: List<String> = effectiveHosts(req)): Boolean {
        val host = shownHost(pageUrl) ?: return false
        return hostAllowed(host, allowedHosts)
    }

    /** JavaScript that checks the real page host before touching its DOM/storage. */
    private fun hostGuardJs(allowedHosts: List<String>, blocked: String): String {
        val hs = JSONArray(allowedHosts).toString()
        return "var hs=$hs;var h=(location.hostname||'').toLowerCase();" +
            "var ok=location.protocol==='https:';if(ok){ok=false;for(var i=0;i<hs.length;i++){var d=hs[i];" +
            "if(h===d||h.slice(-d.length-1)==='.'+d){ok=true;break;}}}" +
            "if(!ok)$blocked"
    }

    /**
     * Starts the step's `extract_js` (an expression for a promise, or a function returning one)
     * once per document; the result lands in `window[key]`. The bridge's code runs as is, on an
     * allowed https page only.
     */
    fun startScript(req: Request, key: String, allowedHosts: List<String> = effectiveHosts(req)): String? {
        val js = req.extractJs ?: return null
        val k = JSONObject.quote(key)
        val guard = hostGuardJs(allowedHosts, "return;")
        return "(function(){$guard var k=$k;if(window[k])return;window[k]={done:false};" +
            "Promise.resolve().then(function(){var r=(\n$js\n);return typeof r==='function'?r():r;})" +
            ".then(function(v){window[k]={done:true,v:(v&&typeof v==='object')?v:{}};}," +
            "function(){window[k]={done:true,v:{}};});})()"
    }

    /** Reads the wanted localStorage keys and the extract result; evaluates to a JSON string. */
    fun pollScript(req: Request, key: String, allowedHosts: List<String> = effectiveHosts(req)): String {
        val keys = JSONArray(localStorageKeys(req)).toString()
        val k = JSONObject.quote(key)
        val guard = hostGuardJs(allowedHosts, "return JSON.stringify({ls:{},x:null});")
        return "(function(){var o={ls:{},x:null};try{$guard var n=$keys;for(var i=0;i<n.length;i++){try{" +
            "var v=window.localStorage.getItem(n[i]);if(v!=null)o.ls[n[i]]=String(v);}catch(e){}}" +
            "var s=window[$k];if(s&&s.done)o.x=s.v;}catch(e){}return JSON.stringify(o);})()"
    }

    /** What [pollScript] evaluated to, as given to evaluateJavascript's callback (a JSON-encoded string). */
    data class Polled(val localStorage: Map<String, String>, val extracted: Map<String, String>?)

    fun parsePoll(result: String?): Polled? {
        if (result == null || result == "null") return null
        return try {
            val inner = JSONArray("[$result]").getString(0)
            val o = JSONObject(inner)
            Polled(strings(o.optJSONObject("ls")), o.optJSONObject("x")?.let { strings(it) })
        } catch (_: JSONException) {
            null
        }
    }

    private fun strings(o: JSONObject?): Map<String, String> {
        if (o == null) return emptyMap()
        val out = LinkedHashMap<String, String>()
        for (k in o.keys()) (o.opt(k) as? String)?.let { if (it.length <= MAX_VALUE) out[k] = it }
        return out
    }

    /** Only the requested fields' values go back (nothing else the page or script offered). */
    fun onlyFields(req: Request, values: Map<String, String>): Map<String, String> =
        values.filterKeys { k -> req.fields.any { it.id == k } }
}
