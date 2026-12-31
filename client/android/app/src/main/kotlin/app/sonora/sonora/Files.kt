package app.sonora.sonora

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.io.FileNotFoundException
import java.io.FileOutputStream
import java.util.concurrent.Executors

/** Puts files in a folder that the person picks in Android's own dialog. The app can reach nothing else. */
class Files(private val activity: Activity, messenger: BinaryMessenger) {
    private val resolver = activity.applicationContext.contentResolver
    private val worker = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    private var waiting: MethodChannel.Result? = null
    private val channel = MethodChannel(messenger, "sonora/files").apply {
        setMethodCallHandler { call, result ->
            when (call.method) {
                "pick" -> {
                    waiting?.success(null)
                    waiting = result
                    try {
                        @Suppress("DEPRECATION")
                        activity.startActivityForResult(Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), PICK)
                    } catch (e: ActivityNotFoundException) {
                        waiting = null
                        result.error("files", "This device has no way to pick a folder.", null)
                    }
                }
                "existing" -> work(result) { existing(Uri.parse(call.argument("tree")!!), call.argument<List<String>>("names")!!) }
                "put" -> work(result) { put(Uri.parse(call.argument("tree")!!), call.argument("name")!!, File(call.argument<String>("file")!!), call.argument("replace")!!) }
                else -> result.notImplemented()
            }
        }
    }

    private fun work(result: MethodChannel.Result, run: () -> Any?) = worker.execute {
        val answer = runCatching(run)
        main.post { answer.fold(result::success) { result.error("files", it.message ?: "The file could not be saved.", null) } }
    }

    fun picked(request: Int, code: Int, data: Intent?): Boolean {
        if (request != PICK) return false
        waiting?.success(if (code == Activity.RESULT_OK) data?.data?.toString() else null)
        waiting = null
        return true
    }

    /** What is in a folder, by name in small letters. */
    private fun list(tree: Uri, folder: String): Map<String, String> {
        val found = HashMap<String, String>()
        val columns = arrayOf(Document.COLUMN_DISPLAY_NAME, Document.COLUMN_DOCUMENT_ID)
        resolver.query(DocumentsContract.buildChildDocumentsUriUsingTree(tree, folder), columns, null, null, null)?.use {
            while (it.moveToNext()) found[(it.getString(0) ?: continue).lowercase()] = it.getString(1)
        } ?: throw FileNotFoundException("The folder cannot be read.")
        return found
    }

    private fun existing(tree: Uri, names: List<String>): List<String> {
        val top = list(tree, DocumentsContract.getTreeDocumentId(tree))
        val folders = HashMap<String, Map<String, String>>()
        return names.filter {
            val folder = it.substringBeforeLast('/', "")
            val files = if (folder.isEmpty()) top else folders.getOrPut(folder) { top[folder.lowercase()]?.let { id -> list(tree, id) } ?: emptyMap() }
            files.containsKey(it.substringAfterLast('/').lowercase())
        }
    }

    /** Without a known type, as Android would otherwise change the ending of some names. */
    private fun create(tree: Uri, folder: String, type: String, name: String): Uri =
        DocumentsContract.createDocument(resolver, DocumentsContract.buildDocumentUriUsingTree(tree, folder), type, name)
            ?: throw FileNotFoundException("Android could not make \"$name\".")

    private fun put(tree: Uri, path: String, file: File, replace: Boolean) {
        val top = DocumentsContract.getTreeDocumentId(tree)
        val name = path.substringAfterLast('/')
        val folder = path.substringBeforeLast('/', "").let {
            if (it.isEmpty()) top else list(tree, top)[it.lowercase()] ?: DocumentsContract.getDocumentId(create(tree, top, Document.MIME_TYPE_DIR, it))
        }
        val old = list(tree, folder)[name.lowercase()]
        if (old != null && !replace) throw FileAlreadyExistsException(file, null, "There is a file with this name already.")
        // The real name only appears on a complete file.
        val part = create(tree, folder, TYPE, "$name.part")
        val done = try {
            copy(file, part)
            if (old != null) DocumentsContract.deleteDocument(resolver, DocumentsContract.buildDocumentUriUsingTree(tree, old))
            runCatching { DocumentsContract.renameDocument(resolver, part, name) }.isSuccess
        } catch (e: Exception) {
            runCatching { DocumentsContract.deleteDocument(resolver, part) }
            throw e
        }
        if (done) return
        // Some places cannot rename.
        runCatching { DocumentsContract.deleteDocument(resolver, part) }
        val whole = create(tree, folder, TYPE, name)
        try {
            copy(file, whole)
        } catch (e: Exception) {
            runCatching { DocumentsContract.deleteDocument(resolver, whole) }
            throw e
        }
    }

    private fun copy(file: File, to: Uri) {
        val copied = resolver.openFileDescriptor(to, "w")?.use { d ->
            FileOutputStream(d.fileDescriptor).use { out ->
                file.inputStream().use { it.copyTo(out, 1 shl 18) }.also { runCatching { d.fileDescriptor.sync() } }
            }
        }
        if (copied != file.length()) throw FileNotFoundException("The file could not be written completely.")
    }

    fun close() {
        channel.setMethodCallHandler(null)
        waiting?.success(null)
        waiting = null
        worker.shutdown()
    }

    private companion object {
        const val PICK = 0x5a7e
        const val TYPE = "application/octet-stream"
    }
}
