package se.sensnology.rave

import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.media.MediaScannerConnection
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import android.util.Base64
import android.util.Log
import android.webkit.CookieManager
import android.webkit.MimeTypeMap
import android.webkit.URLUtil
import android.widget.Toast
import androidx.annotation.RequiresApi
import androidx.core.app.NotificationCompat
import android.app.PendingIntent
import se.sensnology.rave.core.AttachmentGuard
import se.sensnology.rave.core.ContentDisposition
import se.sensnology.rave.core.HttpRedirect
import se.sensnology.rave.core.PageMessage
import se.sensnology.rave.push.Notifier
import java.io.File
import java.io.FileOutputStream
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLDecoder
import java.util.UUID
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

/**
 * Downloads inside the app, so they carry the WebView's cookies and trust the same CAs (the system
 * DownloadManager does neither). Saved to the public Downloads folder; a notification opens them.
 */
class Downloads(context: Context) {
    private val app = context.applicationContext
    private val io: ExecutorService = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())

    /** `blob:` downloads being received from the page in chunks (main thread only). */
    private class BlobDownload(val file: File, val out: FileOutputStream, var nextSeq: Int, val suggestedName: String) {
        val failed = java.util.concurrent.atomic.AtomicBoolean(false)
    }
    private val blobs = HashMap<String, BlobDownload>()

    /** An http(s) URL, fetched with the WebView's cookies for it. */
    fun http(url: String, userAgent: String?, contentDisposition: String?, mimeType: String?) {
        notifyProgress(URLUtil.guessFileName(url, contentDisposition, mimeType))
        io.execute {
            var conn: HttpURLConnection? = null
            try {
                val original = URL(url)
                var current = original
                var redirects = 0
                while (true) {
                    val c = current.openConnection() as HttpURLConnection
                    conn = c
                    c.connectTimeout = 20_000
                    c.readTimeout = 60_000
                    c.instanceFollowRedirects = false
                    // Only the same origin gets the WebView's cookies.
                    if (HttpRedirect.sameOrigin(original, current)) {
                        CookieManager.getInstance().getCookie(current.toString())?.let { c.setRequestProperty("Cookie", it) }
                    }
                    if (!userAgent.isNullOrEmpty()) c.setRequestProperty("User-Agent", userAgent)
                    val code = c.responseCode
                    if (HttpRedirect.isRedirect(code)) {
                        val next = HttpRedirect.next(current, c.getHeaderField("Location"))
                            ?: throw IllegalStateException("HTTP $code")
                        if (redirects >= HttpRedirect.MAX) throw IllegalStateException("Too many redirects")
                        redirects++
                        c.disconnect()
                        current = next
                        continue
                    }
                    if (code !in 200..299) throw IllegalStateException("HTTP $code")
                    val disposition = c.getHeaderField("Content-Disposition") ?: contentDisposition
                    val type = c.contentType?.substringBefore(';')?.trim() ?: mimeType
                    val name = fileName(ContentDisposition.fileName(disposition), current.toString(), disposition, type)
                    c.inputStream.use { save(it, name, type) }
                    break
                }
            } catch (e: Exception) {
                Log.w(TAG, "Download failed: ${e.javaClass.simpleName}")
                failed()
            } finally {
                conn?.disconnect()
            }
        }
    }

    /** A file the app already has (a PDF from the viewer), copied to Downloads as [name]. */
    fun file(source: File, name: String, mimeType: String?) {
        val safe = fileName(name, "download", null, mimeType)
        notifyProgress(safe)
        io.execute {
            try {
                source.inputStream().use { save(it, safe, mimeType) }
            } catch (e: Exception) {
                Log.w(TAG, "File download failed: ${e.javaClass.simpleName}")
                failed()
            }
        }
    }

    /** A `data:` URL (decoded here; nothing to fetch). */
    fun data(url: String, mimeType: String?) {
        io.execute {
            try {
                val comma = url.indexOf(',')
                require(comma > 0)
                val meta = url.substring(5, comma)
                val payload = url.substring(comma + 1)
                val bytes = if (meta.endsWith(";base64")) {
                    Base64.decode(payload, Base64.DEFAULT)
                } else {
                    URLDecoder.decode(payload, "UTF-8").toByteArray()
                }
                val type = meta.substringBefore(';').ifEmpty { mimeType }
                save(bytes.inputStream(), fileName(null, "download", null, type), type)
            } catch (e: Exception) {
                Log.w(TAG, "data: download failed: ${e.javaClass.simpleName}")
                failed()
            }
        }
    }

    /** A new `blob:` download: the id the reader script tags its chunks with. */
    fun startBlob(suggestedName: String): String {
        val id = UUID.randomUUID().toString()
        val file = File(app.cacheDir, "blob-$id")
        blobs[id] = BlobDownload(file, FileOutputStream(file), 0, suggestedName)
        notifyProgress(suggestedName)
        return id
    }

    /** A chunk from the page; only for ids this app started, in order. */
    fun onChunk(chunk: PageMessage.DownloadChunk) {
        val d = blobs[chunk.id] ?: return
        if (chunk.error != null || chunk.seq != d.nextSeq) {
            blobs.remove(chunk.id)
            io.execute {
                runCatching { d.out.close() }
                d.file.delete()
                if (d.failed.compareAndSet(false, true)) failed()
            }
            return
        }
        d.nextSeq++
        val bytes = try {
            Base64.decode(chunk.data, Base64.DEFAULT)
        } catch (_: IllegalArgumentException) {
            onChunk(chunk.copy(error = "base64"))
            return
        }
        if (chunk.last) blobs.remove(chunk.id)
        io.execute {
            if (d.failed.get()) return@execute
            try {
                d.out.write(bytes)
                if (d.file.length() > MAX_BLOB_BYTES) throw IllegalStateException("too large")
                if (chunk.last) {
                    d.out.close()
                    val name = fileName(chunk.name?.takeIf { it.isNotBlank() } ?: d.suggestedName, "download", null, chunk.mime)
                    d.file.inputStream().use { save(it, name, chunk.mime) }
                    d.file.delete()
                }
            } catch (e: Exception) {
                Log.w(TAG, "blob: download failed: ${e.javaClass.simpleName}")
                runCatching { d.out.close() }
                d.file.delete()
                main.post { blobs.remove(chunk.id) }
                if (d.failed.compareAndSet(false, true)) failed()
            }
        }
    }

    private fun fileName(fromHeader: String?, url: String, disposition: String?, mime: String?): String {
        var name = AttachmentGuard.safeName(fromHeader ?: URLUtil.guessFileName(url, disposition, mime), "download")
        if (!name.contains('.') && mime != null) {
            MimeTypeMap.getSingleton().getExtensionFromMimeType(mime)?.let { name = "$name.$it" }
        }
        return name
    }

    private fun save(input: InputStream, name: String, mime: String?) {
        val type = AttachmentGuard.safeType(mime)
        val uri = if (Build.VERSION.SDK_INT >= 29) saveMediaStore(input, name, type) else saveLegacy(input, name, type)
        done(name, uri, type)
    }

    @RequiresApi(29)
    private fun saveMediaStore(input: InputStream, name: String, type: String): Uri {
        val resolver = app.contentResolver
        val values = ContentValues().apply {
            put(MediaStore.Downloads.DISPLAY_NAME, name)
            put(MediaStore.Downloads.MIME_TYPE, type)
            put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS)
            put(MediaStore.Downloads.IS_PENDING, 1)
        }
        val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
            ?: throw IllegalStateException("MediaStore insert failed")
        try {
            resolver.openOutputStream(uri)?.use { input.copyTo(it) } ?: throw IllegalStateException("no stream")
            resolver.update(uri, ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }, null, null)
            return uri
        } catch (e: Exception) {
            resolver.delete(uri, null, null)
            throw e
        }
    }

    /** API 26–28: the public Downloads folder (WRITE_EXTERNAL_STORAGE, asked for by the activity). */
    @Suppress("DEPRECATION")
    private fun saveLegacy(input: InputStream, name: String, type: String): Uri? {
        val dir = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
        dir.mkdirs()
        var file = File(dir, name)
        var n = 1
        val base = name.substringBeforeLast('.')
        val ext = name.substringAfterLast('.', "").let { if (it.isEmpty()) "" else ".$it" }
        while (file.exists()) file = File(dir, "$base (${n++})$ext")
        FileOutputStream(file).use { input.copyTo(it) }
        val scanned = AtomicReference<Uri?>(null)
        val latch = CountDownLatch(1)
        MediaScannerConnection.scanFile(app, arrayOf(file.absolutePath), arrayOf(type)) { _, uri ->
            scanned.set(uri)
            latch.countDown()
        }
        latch.await(5, TimeUnit.SECONDS)
        return scanned.get()
    }

    private fun notifyProgress(name: String) {
        val b = NotificationCompat.Builder(app, Notifier.CHANNEL_DOWNLOADS)
            .setSmallIcon(android.R.drawable.stat_sys_download)
            .setContentTitle(app.getString(R.string.download_running, name))
            .setProgress(0, 0, true)
            .setOngoing(true)
        Notifier.notify(app, NOTE_TAG, b)
    }

    private fun done(name: String, uri: Uri?, type: String) {
        val b = NotificationCompat.Builder(app, Notifier.CHANNEL_DOWNLOADS)
            .setSmallIcon(R.drawable.ic_stat_download)
            .setContentTitle(app.getString(R.string.download_done, name))
            .setAutoCancel(true)
        if (uri != null) {
            val view = Intent(Intent.ACTION_VIEW).setDataAndType(uri, type)
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            b.setContentIntent(
                PendingIntent.getActivity(app, uri.hashCode(), view, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT),
            )
            b.setContentText(app.getString(R.string.download_tap_to_open))
        }
        if (Notifier.canNotify(app)) {
            Notifier.notify(app, NOTE_TAG, b)
        } else {
            toast(app.getString(R.string.download_done, name))
        }
    }

    private fun failed() {
        val b = NotificationCompat.Builder(app, Notifier.CHANNEL_DOWNLOADS)
            .setSmallIcon(R.drawable.ic_stat_download)
            .setContentTitle(app.getString(R.string.download_failed))
            .setAutoCancel(true)
        if (Notifier.canNotify(app)) Notifier.notify(app, NOTE_TAG, b) else toast(app.getString(R.string.download_failed))
    }

    private fun toast(text: String) {
        main.post { Toast.makeText(app, text, Toast.LENGTH_LONG).show() }
    }

    companion object {
        private const val TAG = "RaveDownloads"
        private const val NOTE_TAG = "rave-download"
        const val MAX_BLOB_BYTES = 200L * 1024 * 1024
        /** base64 chunk source size: a multiple of 3, so chunks decode independently. */
        const val BLOB_CHUNK = 786_432

        /**
         * Reads `blob:` [url] in the page and posts it back in `download-chunk` messages over the
         * bridge (the page's own `RaveNative` object; the listener only takes them from the origin).
         */
        fun blobReaderScript(url: String, id: String): String {
            val q = org.json.JSONObject.quote(url)
            val qid = org.json.JSONObject.quote(id)
            return """
                (function(url, id) {
                  function post(o) { o.type = 'download-chunk'; o.id = id; RaveNative.postMessage(JSON.stringify(o)); }
                  var name = (window.__raveDlNames && window.__raveDlNames[url]) || null;
                  fetch(url).then(function(r) { return r.blob(); }).then(function(b) {
                    if (b.size > $MAX_BLOB_BYTES) { post({seq: 0, last: true, error: 'too_large'}); return; }
                    var off = 0, seq = 0;
                    if (b.size === 0) { post({seq: 0, data: '', last: true, name: name, mime: b.type || null}); return; }
                    (function next() {
                      var fr = new FileReader();
                      fr.onload = function() {
                        var s = fr.result; off += $BLOB_CHUNK;
                        var last = off >= b.size;
                        post({seq: seq++, data: s.substring(s.indexOf(',') + 1), last: last, name: name, mime: b.type || null});
                        if (!last) next();
                      };
                      fr.onerror = function() { post({seq: seq, last: true, error: 'read'}); };
                      fr.readAsDataURL(b.slice(off, off + $BLOB_CHUNK));
                    })();
                  }).catch(function(e) { post({seq: 0, last: true, error: String(e)}); });
                })($q, $qid);
            """.trimIndent()
        }

        /**
         * Injected at document start on the Rave origin: remembers the `download` name of blob
         * links (a blob download reaches the app without it) and delays blob URL revocation, so
         * the reader above can still fetch it.
         */
        const val DOCUMENT_START_SCRIPT = """
            (function() {
              if (window.__raveNative) return; window.__raveNative = true;
              var names = window.__raveDlNames = {};
              function note(a) {
                try { if (a && a.href && a.href.indexOf('blob:') === 0 && a.hasAttribute('download')) names[a.href] = a.getAttribute('download') || ''; } catch (e) {}
              }
              var click = HTMLAnchorElement.prototype.click;
              HTMLAnchorElement.prototype.click = function() { note(this); return click.apply(this, arguments); };
              document.addEventListener('click', function(e) { var t = e.target; note(t && t.closest ? t.closest('a') : null); }, true);
              var revoke = URL.revokeObjectURL.bind(URL);
              URL.revokeObjectURL = function(u) { setTimeout(function() { revoke(u); delete names[u]; }, 60000); };
            })();
        """
    }
}
