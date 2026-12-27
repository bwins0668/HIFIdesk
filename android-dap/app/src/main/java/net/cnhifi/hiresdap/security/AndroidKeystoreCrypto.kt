package net.cnhifi.hiresdap.security

import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyInfo
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.Base64
import android.util.Log
import java.security.InvalidKeyException
import java.security.KeyStore
import java.security.KeyStoreException
import java.security.UnrecoverableEntryException
import java.security.UnrecoverableKeyException
import javax.crypto.AEADBadTagException
import javax.crypto.BadPaddingException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.SecretKeyFactory
import javax.crypto.spec.GCMParameterSpec

class KeystoreCryptoException(
    message: String,
    cause: Throwable? = null,
) : RuntimeException(message, cause)

data class KeystoreStatus(
    val available: Boolean,
    val hardwareBacked: Boolean,
    val securityLevel: String,
    val keyAlias: String,
    val algorithm: String,
)

/**
 * Hardware-backed TEE AndroidKeyStore AES-256-GCM credential cipher.
 *
 * Envelope format: `ks:v1:<iv_b64>:<ct_b64>` (12-byte randomized IV + 128-bit GCM auth tag).
 * Strictly fail-closed: never falls back to plaintext or base64 encoding.
 */
object AndroidKeystoreCrypto {
    const val ENVELOPE_PREFIX: String = "ks:v1:"
    const val KEY_ALIAS: String = "hiresdap_master_aes256_v1"

    private const val TAG = "AndroidKeystoreCrypto"
    private const val KEYSTORE_PROVIDER = "AndroidKeyStore"
    private const val TRANSFORMATION = "AES/GCM/NoPadding"
    private const val KEY_SIZE_BITS = 256
    private const val GCM_TAG_BITS = 128
    private const val GCM_IV_BYTES = 12

    private val keyLock = Any()

    fun isEncryptedEnvelope(value: String): Boolean = value.startsWith(ENVELOPE_PREFIX)

    fun ensureInitialized(): Boolean =
        try {
            getOrCreateSecretKey()
            true
        } catch (t: Throwable) {
            Log.w(TAG, "AndroidKeyStore ensureInitialized warning: ${t.message}")
            false
        }

    @Throws(KeystoreCryptoException::class)
    fun encrypt(plain: String): String {
        val plainBytes = plain.toByteArray(Charsets.UTF_8)
        for (attempt in 0..1) {
            try {
                val secretKey = if (attempt == 0) {
                    getOrCreateSecretKey()
                } else {
                    regenerateSecretKey()
                }
                val cipher = Cipher.getInstance(TRANSFORMATION)
                cipher.init(Cipher.ENCRYPT_MODE, secretKey)

                val iv = cipher.iv
                if (iv == null || iv.size != GCM_IV_BYTES) {
                    throw KeystoreCryptoException(
                        "AndroidKeyStore produced invalid GCM IV length: ${iv?.size ?: -1}"
                    )
                }

                val cipherText = cipher.doFinal(plainBytes)
                val ivB64 = Base64.encodeToString(iv, Base64.NO_WRAP)
                val ctB64 = Base64.encodeToString(cipherText, Base64.NO_WRAP)
                return "$ENVELOPE_PREFIX$ivB64:$ctB64"
            } catch (e: KeystoreCryptoException) {
                throw e
            } catch (t: Throwable) {
                if (attempt == 0 && isKeyInvalidatedOrUnrecoverable(t)) {
                    Log.w(TAG, "Keystore master key invalidated during encrypt; rotating master key", t)
                    continue
                }
                throw KeystoreCryptoException("AndroidKeyStore AES-256-GCM encryption failed", t)
            }
        }
        throw KeystoreCryptoException("AndroidKeyStore AES-256-GCM encryption failed after key rotation")
    }

    @Throws(KeystoreCryptoException::class)
    fun decrypt(enc: String): String {
        if (!enc.startsWith(ENVELOPE_PREFIX)) {
            throw KeystoreCryptoException("Unsupported secret envelope prefix (expected $ENVELOPE_PREFIX)")
        }

        val payload = enc.substring(ENVELOPE_PREFIX.length)
        val sep = payload.indexOf(':')
        if (sep <= 0 || sep >= payload.lastIndex || payload.indexOf(':', sep + 1) != -1) {
            throw KeystoreCryptoException("Malformed ks:v1 secret envelope")
        }

        val ivB64 = payload.substring(0, sep)
        val ctB64 = payload.substring(sep + 1)

        val iv: ByteArray
        val cipherText: ByteArray
        try {
            iv = Base64.decode(ivB64, Base64.NO_WRAP)
            cipherText = Base64.decode(ctB64, Base64.NO_WRAP)
        } catch (t: Throwable) {
            throw KeystoreCryptoException("Invalid Base64 in ks:v1 secret envelope", t)
        }
        if (iv.size != GCM_IV_BYTES) {
            throw KeystoreCryptoException("Invalid GCM IV size: ${iv.size}")
        }
        if (cipherText.size < (GCM_TAG_BITS / 8)) {
            throw KeystoreCryptoException("Ciphertext shorter than GCM authentication tag")
        }

        try {
            val secretKey = getExistingSecretKey()
            if (secretKey == null) {
                // Master key wiped/missing after lockscreen reset or device migration:
                // pre-create a fresh TEE key so subsequent re-login succeeds, and degrade
                // stored credential cleanly to empty string (triggers re-login prompt, zero crash).
                Log.w(TAG, "AndroidKeyStore master key '$KEY_ALIAS' missing; degrading stored secret to empty for re-login")
                try {
                    getOrCreateSecretKey()
                } catch (_: Throwable) {
                }
                return ""
            }

            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, secretKey, GCMParameterSpec(GCM_TAG_BITS, iv))
            val plainBytes = cipher.doFinal(cipherText)
            return String(plainBytes, Charsets.UTF_8)
        } catch (e: KeystoreCryptoException) {
            throw e
        } catch (t: Throwable) {
            if (isKeyInvalidatedOrUnrecoverable(t)) {
                Log.w(
                    TAG,
                    "AndroidKeyStore key permanently invalidated/unrecoverable; rotating master key and triggering clean re-login",
                    t,
                )
                try {
                    regenerateSecretKey()
                } catch (_: Throwable) {
                }
                return ""
            }
            if (isAeadTagMismatch(t)) {
                Log.w(
                    TAG,
                    "AndroidKeyStore AES-GCM tag mismatch on stale secret; returning empty credential for clean re-login",
                    t,
                )
                return ""
            }
            throw KeystoreCryptoException("AndroidKeyStore AES-256-GCM decryption failed", t)
        }
    }

    fun getSecurityStatus(): KeystoreStatus {
        return try {
            val key = getOrCreateSecretKey()
            val factory = SecretKeyFactory.getInstance(key.algorithm, KEYSTORE_PROVIDER)
            val info = factory.getKeySpec(key, KeyInfo::class.java) as KeyInfo
            val (hwBacked, level) = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                when (info.securityLevel) {
                    KeyProperties.SECURITY_LEVEL_STRONGBOX -> true to "STRONGBOX"
                    KeyProperties.SECURITY_LEVEL_TRUSTED_ENVIRONMENT -> true to "TEE"
                    KeyProperties.SECURITY_LEVEL_SOFTWARE -> false to "SOFTWARE"
                    KeyProperties.SECURITY_LEVEL_UNKNOWN_SECURE -> true to "SECURE_HW"
                    else -> false to "UNKNOWN"
                }
            } else {
                @Suppress("DEPRECATION")
                val secureHw = info.isInsideSecureHardware
                secureHw to if (secureHw) "TEE" else "SOFTWARE"
            }

            KeystoreStatus(
                available = true,
                hardwareBacked = hwBacked,
                securityLevel = level,
                keyAlias = KEY_ALIAS,
                algorithm = "AES-256-GCM",
            )
        } catch (_: Throwable) {
            KeystoreStatus(
                available = false,
                hardwareBacked = false,
                securityLevel = "UNAVAILABLE",
                keyAlias = KEY_ALIAS,
                algorithm = "AES-256-GCM",
            )
        }
    }

    private fun isKeyInvalidatedOrUnrecoverable(t: Throwable): Boolean {
        var cur: Throwable? = t
        var depth = 0
        while (cur != null && depth < 8) {
            if (cur is KeyPermanentlyInvalidatedException ||
                cur is UnrecoverableKeyException ||
                cur is UnrecoverableEntryException ||
                cur is InvalidKeyException ||
                cur is KeyStoreException
            ) {
                return true
            }
            cur = cur.cause
            depth++
        }
        return false
    }

    private fun isAeadTagMismatch(t: Throwable): Boolean {
        var cur: Throwable? = t
        var depth = 0
        while (cur != null && depth < 8) {
            if (cur is AEADBadTagException || cur is BadPaddingException) {
                return true
            }
            cur = cur.cause
            depth++
        }
        return false
    }

    private fun deleteKeyQuietly(keyStore: KeyStore) {
        try {
            if (keyStore.containsAlias(KEY_ALIAS)) {
                keyStore.deleteEntry(KEY_ALIAS)
            }
        } catch (_: Throwable) {
        }
    }

    private fun generateFreshSecretKeyLocked(): SecretKey {
        val keyGenerator = KeyGenerator.getInstance(
            KeyProperties.KEY_ALGORITHM_AES,
            KEYSTORE_PROVIDER,
        )
        val spec = KeyGenParameterSpec.Builder(
            KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setKeySize(KEY_SIZE_BITS)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setRandomizedEncryptionRequired(true)
            .setUserAuthenticationRequired(false)
            .build()

        keyGenerator.init(spec)
        return keyGenerator.generateKey()
    }

    private fun regenerateSecretKey(): SecretKey {
        synchronized(keyLock) {
            val keyStore = KeyStore.getInstance(KEYSTORE_PROVIDER)
            keyStore.load(null)
            deleteKeyQuietly(keyStore)
            return generateFreshSecretKeyLocked()
        }
    }

    private fun getExistingSecretKey(): SecretKey? {
        synchronized(keyLock) {
            val keyStore = KeyStore.getInstance(KEYSTORE_PROVIDER)
            keyStore.load(null)
            return try {
                val entry = keyStore.getEntry(KEY_ALIAS, null) as? KeyStore.SecretKeyEntry
                entry?.secretKey
            } catch (t: Throwable) {
                if (isKeyInvalidatedOrUnrecoverable(t)) {
                    Log.w(TAG, "Existing AndroidKeyStore entry '$KEY_ALIAS' unrecoverable; evicting", t)
                    deleteKeyQuietly(keyStore)
                    return null
                }
                throw t
            }
        }
    }

    private fun getOrCreateSecretKey(): SecretKey {
        synchronized(keyLock) {
            val keyStore = KeyStore.getInstance(KEYSTORE_PROVIDER)
            keyStore.load(null)
            val existing = try {
                (keyStore.getEntry(KEY_ALIAS, null) as? KeyStore.SecretKeyEntry)?.secretKey
            } catch (t: Throwable) {
                Log.w(TAG, "AndroidKeyStore getEntry('$KEY_ALIAS') failed; regenerating", t)
                deleteKeyQuietly(keyStore)
                null
            }
            if (existing != null) {
                try {
                    val probe = Cipher.getInstance(TRANSFORMATION)
                    probe.init(Cipher.ENCRYPT_MODE, existing)
                    return existing
                } catch (t: Throwable) {
                    if (isKeyInvalidatedOrUnrecoverable(t)) {
                        Log.w(TAG, "Existing AndroidKeyStore key '$KEY_ALIAS' invalidated; regenerating", t)
                        deleteKeyQuietly(keyStore)
                    } else {
                        throw t
                    }
                }
            }

            return generateFreshSecretKeyLocked()
        }
    }
}
