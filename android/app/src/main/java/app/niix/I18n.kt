package app.niix

import java.util.concurrent.ConcurrentHashMap
import uniffi.niix_ffi.translate
import uniffi.niix_ffi.translateWith

private val cache = ConcurrentHashMap<String, String>()

fun forgetTranslations() = cache.clear()

fun tr(english: String): String = cache.getOrPut(english) { translate(english) }

fun trf(english: String, vararg args: Pair<String, Any?>): String =
    translateWith(english, args.associate { (name, value) -> name to value.toString() })
