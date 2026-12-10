import java.util.Properties

plugins {
    id("com.android.application")
    id("kotlin-android")
    // The Flutter Gradle Plugin must be applied after the Android and Kotlin Gradle plugins.
    id("dev.flutter.flutter-gradle-plugin")
}

// Upload-key signing. The keystore and its passwords live outside the repo in
// ~/.planetdesk (or android/key.properties, which is gitignored). Release
// builds fall back to the debug key when the upload keystore is absent so a
// fresh clone can still run `flutter build appbundle`.
val keyPropertiesFile: File? = sequenceOf(
    System.getenv("PLANETDESK_KEY_PROPERTIES"),
    "${System.getProperty("user.home")}/.planetdesk/key.properties",
    rootProject.file("key.properties").absolutePath,
)
    .filterNotNull()
    .map { File(it) }
    .firstOrNull { it.isFile }

val keyProperties = Properties().apply {
    keyPropertiesFile?.inputStream()?.use { load(it) }
}

val uploadStoreFile: File? = keyProperties.getProperty("storeFile")
    ?.let { File(it) }
    ?.let { if (it.isAbsolute) it else keyPropertiesFile!!.parentFile.resolve(it) }

android {
    namespace = "net.planetdesk.planetdesk"
    compileSdk = flutter.compileSdkVersion
    ndkVersion = flutter.ndkVersion

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = JavaVersion.VERSION_17.toString()
    }

    defaultConfig {
        // TODO: Specify your own unique Application ID (https://developer.android.com/studio/build/application-id.html).
        applicationId = "com.hopollo.planetdesk"
        // You can update the following values to match your application needs.
        // For more information, see: https://flutter.dev/to/review-gradle-config.
        // API 30: the Rust client links NDK MediaCodec low-latency APIs.
        minSdk = 30
        targetSdk = flutter.targetSdkVersion
        versionCode = flutter.versionCode
        versionName = flutter.versionName
    }

    signingConfigs {
        val store = uploadStoreFile
        if (store != null && store.isFile &&
            keyProperties.getProperty("storePassword") != null &&
            keyProperties.getProperty("keyAlias") != null &&
            keyProperties.getProperty("keyPassword") != null
        ) {
            create("release") {
                storeFile = store
                storePassword = keyProperties.getProperty("storePassword")
                keyAlias = keyProperties.getProperty("keyAlias")
                keyPassword = keyProperties.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        release {
            val upload = signingConfigs.findByName("release")
            if (upload == null) {
                logger.lifecycle(
                    "No upload keystore at ${keyPropertiesFile ?: "~/.planetdesk/key.properties"}; " +
                        "release build is signed with the debug key.",
                )
            }
            signingConfig = upload ?: signingConfigs.getByName("debug")
            // R8/shrinking stays off until the release build has been verified
            // end to end; Flutter's Dart AOT already does the size work.
            isMinifyEnabled = false
            isShrinkResources = false
        }
    }

    // The Rust controller (libplanetdesk_client.so) is opened with dlopen by bare
    // name, which only resolves once the libraries are extracted from the APK.
    packaging {
        jniLibs {
            useLegacyPackaging = true
        }
    }
}

flutter {
    source = "../.."
}

dependencies {
    // Native Google Sign-In keeps the Dart side plugin-free (no Win symlinks).
    implementation("com.google.android.gms:play-services-auth:21.2.0")
}
