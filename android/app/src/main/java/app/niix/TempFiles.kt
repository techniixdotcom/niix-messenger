package app.niix

import android.content.Context
import java.io.File

object TempFiles {
    private val PREFIXES = listOf("cam_", "rec_", "att_", "open_", "send_", "export-", "import-")

    fun shared(context: Context): File = File(context.cacheDir, "shared").also { it.mkdirs() }

    fun purge(context: Context) {
        runCatching {
            val cacheRoot = context.cacheDir ?: return
            purgeDirectory(File(cacheRoot, "shared"))
            purgeDirectory(cacheRoot)
        }
    }

    private fun purgeDirectory(dir: File) {
        val files = dir.listFiles() ?: return
        for (file in files) {
            if (file.isFile && PREFIXES.any { file.name.startsWith(it) }) file.delete()
        }
    }
}
