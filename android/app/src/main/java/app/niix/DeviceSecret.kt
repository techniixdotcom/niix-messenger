package app.niix

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.security.keystore.StrongBoxUnavailableException
import java.io.File
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * The device secret: 32 random bytes that tie the app's data to this phone.
 *
 * They are stored encrypted under a key that lives in the Android Keystore and can't be taken
 * off the device, so a copy of the app's files is useless anywhere else. The core combines the
 * secret with the passcode; nothing else in the app touches keys.
 */
object DeviceSecret {
    private const val KEYSTORE = "AndroidKeyStore"
    private const val ALIAS = "niix_device_secret"
    private const val FILE = "device.key"
    private const val IV_BYTES = 12
    private const val TAG_BITS = 128
    private const val SECRET_BYTES = 32

    /**
     * The secret, made on first use. Throws if it exists but can't be read: making a new one
     * then would look exactly like a wrong passcode and strand the user's data.
     */
    fun loadOrCreate(context: Context): ByteArray {
        val file = File(context.filesDir, FILE)
        val store = KeyStore.getInstance(KEYSTORE).apply { load(null) }
        if (file.exists()) {
            val key = store.getKey(ALIAS, null) as? SecretKey
                ?: throw IllegalStateException(tr("The device key is missing from the keystore."))
            val bytes = file.readBytes()
            check(bytes.size > IV_BYTES) { tr("The device key file is damaged.") }
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BITS, bytes, 0, IV_BYTES))
            val secret = cipher.doFinal(bytes, IV_BYTES, bytes.size - IV_BYTES)
            check(secret.size == SECRET_BYTES) { tr("The device key file is damaged.") }
            return secret
        }
        val key = newKey(strongBox = true) ?: newKey(strongBox = false)
            ?: throw IllegalStateException(tr("The keystore could not make a key."))
        val secret = ByteArray(SECRET_BYTES).also { SecureRandom().nextBytes(it) }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key)
        val sealed = cipher.iv + cipher.doFinal(secret)
        val temporary = File(context.filesDir, "$FILE.tmp")
        temporary.outputStream().use { out ->
            out.write(sealed)
            out.fd.sync()
        }
        check(temporary.renameTo(file)) { tr("The device key could not be saved.") }
        return secret
    }

    private fun newKey(strongBox: Boolean): SecretKey? = try {
        val spec = KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .setIsStrongBoxBacked(strongBox)
            .build()
        KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE).apply { init(spec) }.generateKey()
    } catch (_: StrongBoxUnavailableException) {
        null
    } catch (_: Exception) {
        null
    }
}
