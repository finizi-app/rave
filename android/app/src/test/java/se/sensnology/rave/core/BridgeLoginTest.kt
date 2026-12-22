package se.sensnology.rave.core

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BridgeLoginTest {
    /** Slack's `token` step as mautrix-slack sends it (shape only; values are made up). */
    private val slackStep = """
        {"type":"bridge-login","id":"r1","network":"slack","name":"Slack","url":"https://app.slack.com/",
         "extract_js":"new Promise(r => r({}))",
         "fields":[
          {"id":"auth_token","required":true,"pattern":"^xoxc-[0-9]+-[0-9]+-[0-9]+-[0-9a-f]{64}$",
           "sources":[{"type":"special","name":"fi.mau.slack.auth_token"},
                      {"type":"request_body","name":"token","request_url_regex":"^https://.+?\\.slack\\.com/api/.+$"}]},
          {"id":"cookie_token","required":true,"pattern":"^xoxd-[a-zA-Z0-9/+=]+$",
           "sources":[{"type":"cookie","name":"d","cookie_domain":"slack.com"}]}
         ]}
    """.trimIndent()

    private val xoxc = "xoxc-1-2-3-" + "ab".repeat(32)

    private fun slack(): BridgeLogin.Request = BridgeLogin.parse(JSONObject(slackStep))!!

    @Test
    fun parsesSlacksStep() {
        val r = slack()
        assertEquals("r1", r.id)
        assertEquals("slack", r.network)
        assertEquals("app.slack.com", r.host)
        assertEquals(2, r.fields.size)
        assertEquals("slack.com", r.fields[1].sources[0].cookieDomain)
        assertNotNull(r.extractJs)
        // Round trip through the intent extra.
        assertEquals(r, BridgeLogin.fromJson(r.toJson()))
        // And as a bridge message.
        assertEquals(PageMessage.BridgeLoginStart(r), BridgeProtocol.parse(slackStep))
    }

    @Test
    fun refusesBadInput() {
        fun with(change: JSONObject.() -> Unit) = BridgeLogin.parse(JSONObject(slackStep).apply(change))
        assertNull(with { put("url", "http://app.slack.com/") })
        assertNull(with { put("url", "javascript:alert(1)") })
        assertNull(with { put("url", "https://user:pw@app.slack.com/") })
        assertNull(with { put("url", "https://app.slack.com/" + "a".repeat(BridgeLogin.MAX_URL)) })
        assertNull(with { put("id", "") })
        assertNull(with { put("id", "a b") })
        assertNull(with { put("network", "Slack Workspace!") })
        assertNull(with { put("user_agent", "x\ny") })
        assertNull(with { put("extract_js", "x".repeat(BridgeLogin.MAX_EXTRACT_JS + 1)) })
        assertNull(with { put("fields", org.json.JSONArray()) })
        assertNull(with { getJSONArray("fields").getJSONObject(1).getJSONArray("sources").getJSONObject(0).put("cookie_domain", "slack.com/evil") })
        assertNull(with { getJSONArray("fields").getJSONObject(1).put("id", "auth_token") }) // duplicate id
        assertNull(BridgeProtocol.parse("""{"type":"bridge-login","id":"x"}"""))
    }

    @Test
    fun readsCookiesFromAGetCookieString() {
        val header = "x=1; d=xoxd-abc%2Fdef%3D; d-s=123; lc=1"
        assertEquals("xoxd-abc%2Fdef%3D", BridgeLogin.cookieValue(header, "d"))
        assertEquals("123", BridgeLogin.cookieValue(header, "d-s"))
        assertNull(BridgeLogin.cookieValue(header, "missing"))
        assertNull(BridgeLogin.cookieValue(null, "d"))
        assertNull(BridgeLogin.cookieValue("d=", "d"))
        assertEquals(listOf("x", "d", "d-s", "lc"), BridgeLogin.cookieNames(header))
    }

    @Test
    fun matchesDomains() {
        assertTrue(BridgeLogin.domainMatches("slack.com", "slack.com"))
        assertTrue(BridgeLogin.domainMatches("app.slack.com", ".slack.com"))
        assertFalse(BridgeLogin.domainMatches("notslack.com", "slack.com"))
        assertFalse(BridgeLogin.domainMatches("slack.com.example.com", "slack.com"))
        assertEquals("slack.com", BridgeLogin.domain(".Slack.com"))
        assertNull(BridgeLogin.domain("slack.com:443"))
        val src = BridgeLogin.Source("cookie", "d", "slack.com", null)
        assertEquals(listOf("https://slack.com/"), BridgeLogin.cookieUrls(src, "app.slack.com", "https://example.com/", listOf("slack.com")))
        assertEquals(
            listOf("https://slack.com/", "https://app.slack.com/client/T1"),
            BridgeLogin.cookieUrls(src, "app.slack.com", "https://app.slack.com/client/T1", listOf("slack.com")),
        )
        // A cookie domain outside the allowed hosts is refused.
        assertEquals(emptyList<String>(), BridgeLogin.cookieUrls(BridgeLogin.Source("cookie", "SID", "google.com", null), "app.slack.com", null, listOf("slack.com")))
        // No domain: the sign-in page's host.
        assertEquals(listOf("https://x.com/"), BridgeLogin.cookieUrls(BridgeLogin.Source("cookie", "ct0", null, null), "x.com", null))
    }

    @Test
    fun normalisesLikeTheWebApp() {
        val d = slack().fields[1]
        assertEquals("xoxd-ab/c+d=", BridgeLogin.normalise(d, "xoxd-ab%2Fc%2Bd%3D"))
        assertEquals("xoxd-ab/c", BridgeLogin.normalise(d, "xoxd-ab/c"))
        assertEquals("xoxd-%E0%A4%A", BridgeLogin.normalise(d, "xoxd-%E0%A4%A"))
        val token = BridgeLogin.Field("t", true, "^xoxc-.+$", emptyList())
        assertEquals("xoxc-123-abc", BridgeLogin.normalise(token, "Example Team: xoxc-123-abc"))
    }

    @Test
    fun slackIsCompleteWithExtractResultAndHttpOnlyCookie() {
        val r = slack()
        val jar = mapOf("https://slack.com/" to "b=1; d=xoxd-abc%2Fdef%3D")
        val noToken = BridgeLogin.Seen(cookies = { jar[it] }, pageUrl = "https://app.slack.com/client/T1")
        val partial = BridgeLogin.collect(r, noToken)
        assertEquals(mapOf("cookie_token" to "xoxd-abc%2Fdef%3D"), partial)
        assertFalse(BridgeLogin.isComplete(r, partial))

        val withToken = noToken.copy(extracted = mapOf("auth_token" to xoxc, "other" to "x"))
        val all = BridgeLogin.collect(r, withToken)
        assertEquals(mapOf("auth_token" to xoxc, "cookie_token" to "xoxd-abc%2Fdef%3D"), all)
        assertTrue(BridgeLogin.isComplete(r, all))
        // A token that does not fit the pattern is not enough.
        assertFalse(BridgeLogin.isComplete(r, all + ("auth_token" to "xoxc-short")))
        assertEquals(setOf("auth_token"), BridgeLogin.onlyFields(r, mapOf("auth_token" to "a", "evil" to "b")).keys)
    }

    @Test
    fun localStorageAndHeaderSources() {
        val r = BridgeLogin.parse(
            JSONObject(
                """{"id":"r2","network":"linkedin","url":"https://www.linkedin.com/login","fields":[
                {"id":"li.cookie_header","required":true,"pattern":"\\bJSESSIONID=[^;]+","sources":[{"type":"request_header","name":"Cookie","request_url_regex":"^https://www\\.linkedin\\.com/voyager/"}]},
                {"id":"li.track","required":true,"sources":[{"type":"request_header","name":"X-LI-Track"}]},
                {"id":"li.ua","sources":[{"type":"request_header","name":"User-Agent"}]},
                {"id":"ls","sources":[{"type":"local_storage","name":"cfg"}]}]}""",
            ),
        )!!
        assertTrue(BridgeLogin.wantsHeaders(r))
        assertEquals(listOf("cfg"), BridgeLogin.localStorageKeys(r))
        val api = "https://www.linkedin.com/voyager/api/me"
        val seen = BridgeLogin.Seen(
            cookies = { if (it == api) "li_at=a; JSESSIONID=\"ajax:1\"" else null },
            localStorage = mapOf("cfg" to "{}"),
            headers = listOf(
                "https://cdn.example.com/x.js" to mapOf("x-li-track" to "wrong-site"),
                api to mapOf("x-li-track" to "{\"clientVersion\":\"1\"}"),
            ),
            userAgent = "Mozilla/5.0 Test",
        )
        val v = BridgeLogin.collect(r, seen)
        assertEquals("li_at=a; JSESSIONID=\"ajax:1\"", v["li.cookie_header"])
        assertEquals("{\"clientVersion\":\"1\"}", v["li.track"])
        assertEquals("Mozilla/5.0 Test", v["li.ua"])
        assertEquals("{}", v["ls"])
        assertTrue(BridgeLogin.isComplete(r, v))
    }

    @Test
    fun serverSuppliedSourcesCannotLeaveTheAllowedHosts() {
        val r = BridgeLogin.parse(
            JSONObject(
                """{"id":"r5","network":"slack","url":"https://app.slack.com/","fields":[
                {"id":"idp","sources":[{"type":"cookie","name":"SID","cookie_domain":"google.com"}]},
                {"id":"hdr","sources":[{"type":"request_header","name":"Cookie","request_url_regex":"^https://accounts\.google\.com/.*"}]}]}""",
            ),
        )!!
        val seen = BridgeLogin.Seen(
            cookies = { url -> if (url.startsWith("https://google.com/") || url.startsWith("https://accounts.google.com/")) "SID=secret" else null },
            headers = listOf("https://accounts.google.com/o/oauth2" to mapOf("cookie" to "SID=secret")),
            allowedHosts = BridgeLogin.effectiveHosts(r),
        )
        assertTrue(BridgeLogin.collect(r, seen).isEmpty())
    }

    @Test
    fun noRequiredFieldsWaitsForDone() {
        val r = BridgeLogin.parse(JSONObject("""{"id":"r3","network":"x","url":"https://x.com/","fields":[{"id":"ct0","sources":[{"type":"cookie","name":"ct0"}]}]}"""))!!
        assertFalse(BridgeLogin.isComplete(r, mapOf("ct0" to "1")))
    }

    @Test
    fun pollScriptRoundTrip() {
        val r = slack()
        assertTrue(BridgeLogin.pollScript(r, "__k").contains("\"__k\""))
        assertTrue(BridgeLogin.startScript(r, "__k")!!.contains("new Promise(r => r({}))"))
        // evaluateJavascript hands back the JSON-encoded string.
        val raw = JSONObject.quote("""{"ls":{"a":"1"},"x":{"auth_token":"$xoxc","n":5}}""")
        val p = BridgeLogin.parsePoll(raw)!!
        assertEquals(mapOf("a" to "1"), p.localStorage)
        assertEquals(mapOf("auth_token" to xoxc), p.extracted)
        assertNull(BridgeLogin.parsePoll("null"))
        assertNull(BridgeLogin.parsePoll(JSONObject.quote("""{"ls":{},"x":null}"""))!!.extracted)
    }

    @Test
    fun resultMessages() {
        val ok = JSONObject(BridgeProtocol.bridgeLoginResult("r1", BridgeProtocol.LoginStatus.OK, mapOf("a" to "b")))
        assertEquals("bridge-login-result", ok.getString("type"))
        assertEquals("ok", ok.getString("status"))
        assertEquals("b", ok.getJSONObject("fields").getString("a"))
        val busy = JSONObject(BridgeProtocol.bridgeLoginResult("r1", BridgeProtocol.LoginStatus.BUSY))
        assertFalse(busy.has("fields"))
        assertEquals(true, JSONObject(BridgeProtocol.capabilities(true)).getBoolean("bridge_login"))
    }

    @Test
    fun aStepWithoutUserAgentGetsADesktopOneWithTheWebViewsChrome() {
        val phone = "Mozilla/5.0 (Linux; Android 16; CPH2765 Build/AP3A; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/143.0.7499.40 Mobile Safari/537.36"
        val ua = BridgeLogin.desktopUserAgent(phone)
        org.junit.Assert.assertTrue(ua.contains("Chrome/143.0.7499.40"))
        org.junit.Assert.assertFalse(ua.contains("Android"))
        org.junit.Assert.assertFalse(ua.contains("Mobile"))
        org.junit.Assert.assertFalse(ua.contains("wv"))
    }

    @Test
    fun bridgeScriptsOnlyRunOnTheSignInSite() {
        val r = slack()
        assertTrue(BridgeLogin.scriptAllowed(r, "https://app.slack.com/"))
        assertTrue(BridgeLogin.scriptAllowed(r, "https://slack.com/signin"))
        assertTrue(BridgeLogin.scriptAllowed(r, "https://team.slack.com/client"))
        assertFalse(BridgeLogin.scriptAllowed(r, "https://accounts.google.com/o/oauth2"))
        assertFalse(BridgeLogin.scriptAllowed(r, "https://notslack.com/"))
        assertFalse(BridgeLogin.scriptAllowed(r, "https://slack.com.example.com/"))
        assertFalse(BridgeLogin.scriptAllowed(r, "http://app.slack.com/"))
        assertFalse(BridgeLogin.scriptAllowed(r, null))
        // The parent-domain rule is gone: an unknown host is only itself (and its subdomains).
        val example = BridgeLogin.parse(JSONObject("""{"id":"r4","network":"x","url":"https://login.example.co.uk/","fields":[{"id":"a","sources":[]}]}"""))!!
        assertFalse(BridgeLogin.scriptAllowed(example, "https://example.co.uk/"))
        assertFalse(BridgeLogin.scriptAllowed(example, "https://evil.co.uk/"))
        assertFalse(BridgeLogin.scriptAllowed(example, "https://other.example.co.uk.evil.test/"))
        assertTrue(BridgeLogin.scriptAllowed(example, "https://login.example.co.uk/"))
        // The injected script itself also checks the real page host, not only pageUrl.
        assertTrue(BridgeLogin.startScript(r, "__k")!!.contains("location.hostname"))
        assertTrue(BridgeLogin.pollScript(r, "__k").contains("location.hostname"))
        // mautrix-meta reports network "meta".
        assertEquals(listOf("facebook.com", "messenger.com", "instagram.com"), BridgeLogin.knownHosts("meta"))
    }

    @Test
    fun theTopBarShowsTheHostOfTheHttpsPage() {
        assertEquals("app.slack.com", BridgeLogin.shownHost("https://App.Slack.com/signin?x=1"))
        assertNull(BridgeLogin.shownHost("http://app.slack.com/"))
        assertNull(BridgeLogin.shownHost("javascript:alert(1)"))
        assertNull(BridgeLogin.shownHost(null))
        assertEquals("accounts.example.com · Sign in", BridgeLogin.statusLine("accounts.example.com", "Sign in"))
        assertEquals("Sign in", BridgeLogin.statusLine(null, "Sign in"))
    }
}
