# Preserve JNI entrypoints and reverse-JNI callbacks invoked from libhires_core.so
# Covers all external funs plus @JvmStatic reverse-JNI callbacks (onNativeEvent,
# keystoreEncrypt, keystoreDecrypt, sealPlaintext, openCiphertext, etc.)
-keep,includedescriptorclasses class net.cnhifi.hiresdap.core.NativeBridge { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.core.NativeBridge$** { *; }
-keep,includedescriptorclasses interface net.cnhifi.hiresdap.core.NativeEventListener { *; }

# Preserve Android Keystore TEE AES-256-GCM crypto bridge & exceptions invoked via JNI
-keep,includedescriptorclasses class net.cnhifi.hiresdap.security.AndroidKeystoreCrypto { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.security.AndroidKeystoreCrypto$** { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.security.KeystoreCryptoException { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.security.KeystoreStatus { *; }

# Preserve all native JNI methods and their parameter/return descriptor classes across all classes
-keepclasseswithmembernames,includedescriptorclasses class * {
    native <methods>;
}

# Preserve Application, Activity, Foreground Playback Service, MediaButtonReceiver, and FileProvider entries
-keep,includedescriptorclasses class net.cnhifi.hiresdap.HiResDapApp { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.MainActivity { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.widget.** { *; }
-keep,includedescriptorclasses class androidx.media.session.MediaButtonReceiver { *; }
-keep,includedescriptorclasses class androidx.core.content.FileProvider { *; }

# Preserve audio HAL engine, USB UAC2 host controller, foreground service, and top-level audio DTOs/callbacks
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.DirectAudioTrackEngine { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.DirectAudioTrackEngine$** { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.UsbDacHostController { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.UsbDacHostController$** { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.HiResPlaybackService { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.HiResPlaybackService$** { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.HardwareDrainReason { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.HardwareDrainReason$** { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.OutputPcmFormat { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.OutputPcmFormat$** { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.DirectStreamConfig { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.AudioOutputDeviceInfo { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.HardwareAudioCapabilities { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.DirectAudioRouteState { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.UsbDacState { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.BackgroundTransferKind { *; }
-keep,includedescriptorclasses class net.cnhifi.hiresdap.audio.PlaybackNotificationMeta { *; }
-keep,includedescriptorclasses interface net.cnhifi.hiresdap.audio.TransportCommandHandler { *; }
-keepclassmembers class * implements net.cnhifi.hiresdap.audio.TransportCommandHandler {
    <fields>;
    <methods>;
}

# Preserve Models.kt DTOs, JSON envelopes, NativeCommands constants, and all app enum constants (R8 fullMode safe)
-keep,includedescriptorclasses class net.cnhifi.hiresdap.state.** { *; }
-keep enum net.cnhifi.hiresdap.** { *; }
-keepclassmembers enum * {
    public static **[] values();
    public static ** valueOf(java.lang.String);
}

# Keep generic signatures, exception tables, and annotations required for JNI/Compose/reflection
-keepattributes Signature,InnerClasses,EnclosingMethod,Exceptions,RuntimeVisibleAnnotations,RuntimeVisibleParameterAnnotations,AnnotationDefault,SourceFile,LineNumberTable
