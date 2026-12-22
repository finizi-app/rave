package se.sensnology.rave

import android.annotation.SuppressLint
import android.app.AlertDialog
import android.content.Intent
import android.graphics.Bitmap
import android.net.http.SslError
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.View
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.GeolocationPermissions
import android.webkit.PermissionRequest
import android.webkit.RenderProcessGoneDetail
import android.webkit.SslErrorHandler
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.FrameLayout
import android.widget.ImageButton
import android.widget.ProgressBar
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.webkit.Profile
import androidx.webkit.ProfileStore
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import org.json.JSONException
import org.json.JSONObject
import se.sensnology.rave.core.BridgeLogin
import java.util.Locale
import java.util.UUID

/**
 * Signs in to a chat network for a bridge's `cookies` step: the network's page in a WebView of
 * its own (a separate WebView profile, so Rave's cookies are never seen or touched), polled once a
 * second for the step's fields (cookies through the profile's CookieManager, HttpOnly included;
 * localStorage and `extract_js` in the page; request headers as requests go out). When all
 * required fields are there, or on Done, they go back to [MainActivity]; then the profile and
 * everything the network left in it is deleted. Values are never logged or stored.
 *
 * Started only when [isSupported] (WebView profiles); hence RequiresFeature is suppressed.
 */
@SuppressLint("RequiresFeature")
class BridgeLoginActivity : ComponentActivity() {
    private val main = Handler(Looper.getMainLooper())
    private lateinit var req: BridgeLogin.Request
    private lateinit var profile: Profile
    private lateinit var cookies: CookieManager
    private var webView: WebView? = null
    private lateinit var status: TextView
    private lateinit var progress: ProgressBar

    /** The `window` property the extract script's result lands in (per sign-in). */
    private val key = "__raveLogin" + UUID.randomUUID().toString().replace("-", "")
    /** Hosts allowed for this sign-in (built-in table, or the unknown host the user confirmed). */
    private var allowedHosts: List<String> = emptyList()
    @Volatile private var pageUrl: String? = null
    /** What the status line says after the host (the hint, then the fields found). */
    private var statusText = ""
    private var localStorage: Map<String, String> = emptyMap()
    private var extracted: Map<String, String> = emptyMap()
    private val headers = ArrayList<Pair<String, Map<String, String>>>()
    private var done = false
    private var polling = false

    private val poll = object : Runnable {
        override fun run() {
            if (done) return
            pollOnce { complete -> if (complete) finishWith(RESULT_OK) else main.postDelayed(this, POLL_MS) }
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        val r = BridgeLogin.fromJson(intent.getStringExtra(EXTRA_REQUEST))
        if (r == null || !isSupported()) {
            setResult(RESULT_ERROR)
            finish()
            return
        }
        req = r
        setContentView(R.layout.activity_bridge_login)
        val root = findViewById<View>(R.id.login_root)
        ViewCompat.setOnApplyWindowInsetsListener(root) { v, insets ->
            val bars = insets.getInsets(
                WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime(),
            )
            v.setPadding(bars.left, bars.top, bars.right, bars.bottom)
            WindowInsetsCompat.CONSUMED
        }
        findViewById<TextView>(R.id.login_title).text = getString(R.string.bridge_login_title, req.name)
        status = findViewById(R.id.login_status)
        setStatus(getString(R.string.bridge_login_hint))
        progress = findViewById(R.id.login_progress)
        findViewById<ImageButton>(R.id.login_cancel).setOnClickListener { finishWith(RESULT_CANCELED) }
        findViewById<Button>(R.id.login_done).setOnClickListener { pollOnce { finishWith(RESULT_OK) } }
        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    val wv = webView
                    if (wv != null && wv.canGoBack()) wv.goBack() else finishWith(RESULT_CANCELED)
                }
            },
        )

        profile = ProfileStore.getInstance().getOrCreateProfile(PROFILE)
        cookies = profile.cookieManager
        val wv = WebView(this)
        WebViewCompat.setProfile(wv, PROFILE)
        wv.layoutParams = FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
        with(wv.settings) {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = false
            mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            setSupportMultipleWindows(false)
            javaScriptCanOpenWindowsAutomatically = false
            setGeolocationEnabled(false)
            userAgentString = req.userAgent ?: BridgeLogin.desktopUserAgent(userAgentString)
            // A desktop page, fitted to the phone's width.
            useWideViewPort = true
            loadWithOverviewMode = true
            builtInZoomControls = true
            displayZoomControls = false
        }
        cookies.setAcceptCookie(true)
        cookies.setAcceptThirdPartyCookies(wv, true)
        wv.webViewClient = Client()
        wv.webChromeClient = Chrome()
        findViewById<FrameLayout>(R.id.login_content).addView(wv)
        webView = wv
        val builtin = BridgeLogin.knownHosts(req.network)
        if (builtin != null) {
            if (!BridgeLogin.hostAllowed(req.host, builtin)) {
                Log.w(TAG, "Sign-in host not allowed for ${req.network}")
                finishWith(RESULT_ERROR)
                return
            }
            allowedHosts = builtin
            loadSignIn()
        } else {
            // Unknown network: show the host and let the user confirm it.
            AlertDialog.Builder(this)
                .setTitle(getString(R.string.bridge_login_title, req.host))
                .setMessage(R.string.bridge_login_confirm)
                .setPositiveButton(R.string.ok) { _, _ ->
                    allowedHosts = listOf(req.host)
                    loadSignIn()
                }
                .setNegativeButton(R.string.cancel) { _, _ -> finishWith(RESULT_CANCELED) }
                .setOnCancelListener { finishWith(RESULT_CANCELED) }
                .show()
        }
    }

    private fun loadSignIn() {
        val wv = webView ?: return
        Log.i(TAG, "In-app sign-in started for ${req.network}")
        // Start clean: nothing of an earlier sign-in (a crash may have left it).
        cookies.removeAllCookies { _ ->
            profile.webStorage.deleteAllData()
            if (!done) wv.loadUrl(req.url)
        }
    }

    override fun onResume() {
        super.onResume()
        webView?.onResume()
    }

    override fun onPause() {
        webView?.onPause()
        super.onPause()
    }

    override fun onDestroy() {
        // Gone without an answer (the system closed it): still wipe the network's session.
        if (::req.isInitialized && !done) {
            done = true
            wipe()
        }
        super.onDestroy()
    }

    private inner class Client : WebViewClient() {
        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
            // Sign-in pages stay here; app links (slack://, intent:) and plain http do not open.
            return request.url.scheme?.lowercase(Locale.ROOT) != "https"
        }

        override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
            if (BridgeLogin.wantsHeaders(req)) {
                val h = request.requestHeaders.mapKeys { it.key.lowercase(Locale.ROOT) }
                synchronized(headers) {
                    headers.add(request.url.toString() to h)
                    while (headers.size > MAX_HEADER_SETS) headers.removeAt(0)
                }
            }
            return null
        }

        override fun onPageStarted(view: WebView, url: String?, favicon: Bitmap?) {
            pageUrl = url
            progress.visibility = View.VISIBLE
            setStatus(statusText)
        }

        override fun doUpdateVisitedHistory(view: WebView, url: String?, isReload: Boolean) {
            // Pages that change their address without loading (single-page sign-ins).
            pageUrl = url
            setStatus(statusText)
        }

        override fun onPageFinished(view: WebView, url: String?) {
            pageUrl = url
            progress.visibility = View.GONE
            if (done) return
            if (BridgeLogin.scriptAllowed(req, url, allowedHosts)) {
                BridgeLogin.startScript(req, key, allowedHosts)?.let { view.evaluateJavascript(it, null) }
            }
            if (!polling) {
                polling = true
                main.postDelayed(poll, POLL_MS)
            }
        }

        override fun onReceivedSslError(view: WebView, handler: SslErrorHandler, error: SslError) {
            handler.cancel()
        }

        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
            Log.w(TAG, "Sign-in page renderer gone (crash=${detail.didCrash()})")
            finishWith(RESULT_ERROR)
            return true
        }
    }

    private inner class Chrome : WebChromeClient() {
        override fun onPermissionRequest(request: PermissionRequest) = request.deny()

        override fun onGeolocationPermissionsShowPrompt(origin: String?, callback: GeolocationPermissions.Callback) =
            callback.invoke(origin, false, false)

        override fun onShowFileChooser(
            webView: WebView,
            filePathCallback: ValueCallback<Array<android.net.Uri>>,
            fileChooserParams: FileChooserParams,
        ): Boolean {
            filePathCallback.onReceiveValue(null)
            return true
        }
    }

    /** Reads the page and the cookies; [then] hears whether every required field is there. */
    private fun pollOnce(then: (Boolean) -> Unit) {
        val wv = webView
        if (wv == null || done) {
            then(false)
            return
        }
        fun report() {
            val found = current()
            val required = req.fields.count { it.required }
            val have = req.fields.count { it.required && found.containsKey(it.id) }
            if (required > 0) setStatus(getString(R.string.bridge_login_progress, have, required))
            then(BridgeLogin.isComplete(req, found))
        }
        if (!BridgeLogin.scriptAllowed(req, pageUrl, allowedHosts)) {
            report()
            return
        }
        wv.evaluateJavascript(BridgeLogin.pollScript(req, key, allowedHosts)) { result ->
            if (done) return@evaluateJavascript
            BridgeLogin.parsePoll(result)?.let { p ->
                localStorage = p.localStorage
                p.extracted?.let { extracted = it }
            }
            report()
        }
    }

    /** The status line: the host of the page shown, then [text]. */
    private fun setStatus(text: String) {
        statusText = text
        status.text = BridgeLogin.statusLine(BridgeLogin.shownHost(pageUrl), text)
    }

    private fun current(): Map<String, String> {
        val seen = BridgeLogin.Seen(
            cookies = { url -> cookies.getCookie(url) },
            localStorage = localStorage,
            extracted = extracted,
            headers = synchronized(headers) { headers.toList() },
            pageUrl = pageUrl,
            userAgent = webView?.settings?.userAgentString,
            allowedHosts = allowedHosts,
        )
        return BridgeLogin.onlyFields(req, BridgeLogin.collect(req, seen))
    }

    private fun finishWith(code: Int) {
        if (done) return
        val fields = if (code == RESULT_OK) current() else emptyMap()
        done = true
        main.removeCallbacks(poll)
        val data = Intent().putExtra(EXTRA_ID, req.id)
        if (code == RESULT_OK) data.putExtra(EXTRA_FIELDS, JSONObject(fields as Map<*, *>).toString())
        setResult(code, data)
        Log.i(TAG, "In-app sign-in for ${req.network} ended (${if (code == RESULT_OK) "${fields.size} field(s)" else "code $code"})")
        wipe()
        finish()
    }

    /** Removes the network's cookies and storage, then the WebView and its profile. */
    private fun wipe() {
        main.removeCallbacks(poll)
        val wv = webView
        webView = null
        wv?.let {
            it.stopLoading()
            (it.parent as? ViewGroup)?.removeView(it)
        }
        if (::profile.isInitialized) {
            cookies.removeAllCookies(null)
            cookies.flush()
            profile.webStorage.deleteAllData()
        }
        wv?.destroy()
        // The profile can only go once no WebView uses it; MainActivity tries again at start.
        main.post { deleteProfile() }
    }

    companion object {
        private const val TAG = "Rave"
        const val EXTRA_REQUEST = "se.sensnology.rave.extra.BRIDGE_LOGIN"
        const val EXTRA_ID = "se.sensnology.rave.extra.BRIDGE_LOGIN_ID"
        const val EXTRA_FIELDS = "se.sensnology.rave.extra.BRIDGE_LOGIN_FIELDS"
        const val RESULT_ERROR = RESULT_FIRST_USER
        const val PROFILE = "bridge-login"
        private const val POLL_MS = 1000L
        private const val MAX_HEADER_SETS = 200

        /** Needs WebView profiles, so the network's session never mixes with Rave's. */
        fun isSupported(): Boolean = WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)

        /** Deletes the sign-in profile if one is left (main thread, WebView loaded). */
        fun deleteProfile() {
            if (!isSupported()) return
            try {
                ProfileStore.getInstance().deleteProfile(PROFILE)
            } catch (_: IllegalStateException) {
                // Still in use: the next start removes it.
            }
        }

        /** The fields in a result, or null. */
        fun fieldsFrom(data: Intent?): Map<String, String>? {
            val json = data?.getStringExtra(EXTRA_FIELDS) ?: return null
            return try {
                val o = JSONObject(json)
                o.keys().asSequence().mapNotNull { k -> (o.opt(k) as? String)?.let { k to it } }.toMap()
            } catch (_: JSONException) {
                null
            }
        }
    }
}
