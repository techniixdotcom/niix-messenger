package app.niix

import java.util.concurrent.ConcurrentHashMap
import uniffi.niix_ffi.translate
import uniffi.niix_ffi.translateCount
import uniffi.niix_ffi.translateWith

/*
 * Translations: the same catalogs as the Linux app, kept in the Rust core. Text is written in
 * English and wrapped in tr, trf or trn; the English is the key, and anything not translated
 * shows in English. Placeholders are written {name}.
 */

private val cache = ConcurrentHashMap<String, String>()

/** Forgets translations looked up so far: call after the language changes. */
fun forgetTranslations() = cache.clear()

/** [english] in the current language. */
fun tr(english: String): String = cache.getOrPut(english) { translate(english) }

/** [english] in the current language, with each {name} filled from [args]. */
fun trf(english: String, vararg args: Pair<String, Any?>): String =
    translateWith(english, args.associate { (name, value) -> name to value.toString() })

/** The right form of [one]/[other] for [count] in the current language, {count} and [args] filled. */
fun trn(one: String, other: String, count: Long, vararg args: Pair<String, Any?>): String =
    translateCount(one, other, count.coerceAtLeast(0).toULong(), args.associate { (name, value) -> name to value.toString() })
