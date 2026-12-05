plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

android {
    namespace = "sh.whitebox.app"
    compileSdk = 35

    defaultConfig {
        applicationId = "sh.whitebox.app"
        // Android 12: the Keystore holds ECDH (key agreement) keys from here on,
        // so both of this phone's keys can live in it (docs/security.md).
        minSdk = 31
        targetSdk = 35
        versionCode = 1
        versionName = "1.0"
    }

    signingConfigs {
        // Debug only. Without the property, AGP's per-machine key
        // (~/.android/debug.keystore). With it, a key of your own outside the
        // repo, so `adb install -r` from any checkout keeps the app's data (its
        // pairing keys). In ~/.gradle/gradle.properties:
        //   whitebox.debugKeystore=/path/to/debug.keystore
        // (alias androiddebugkey, passwords "android"). Never for release.
        providers.gradleProperty("whitebox.debugKeystore").orNull?.takeIf { it.isNotBlank() }?.let { path ->
            val store = file(path)
            check(store.isFile) { "whitebox.debugKeystore: no keystore at $path" }
            getByName("debug") {
                storeFile = store
                storePassword = "android"
                keyAlias = "androiddebugkey"
                keyPassword = "android"
            }
        }
    }

    buildTypes {
        getByName("release") {
            isMinifyEnabled = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
    buildFeatures {
        compose = true
    }
    packaging {
        resources.excludes += setOf("META-INF/*.kotlin_module", "META-INF/versions/9/previous-compilation-data.bin")
    }
}

dependencies {
    implementation(project(":kit"))

    implementation(platform("androidx.compose:compose-bom:2024.10.01"))
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.core:core-ktx:1.13.1")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.7")
    implementation("androidx.lifecycle:lifecycle-process:2.8.7")
    // BiometricPrompt needs a FragmentActivity.
    implementation("androidx.fragment:fragment-ktx:1.8.5")
    implementation("androidx.biometric:biometric:1.1.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")

    // WebRTC (the same build HyperVNC uses on Android).
    implementation("io.github.webrtc-sdk:android:150.7871.01")

    // Scanning invites: CameraX frames, decoded by ZXing (no Google services).
    implementation("androidx.camera:camera-camera2:1.4.0")
    implementation("androidx.camera:camera-lifecycle:1.4.0")
    implementation("androidx.camera:camera-view:1.4.0")
    // Also draws the setup and invite QR codes.
    implementation("com.google.zxing:core:3.5.3")

    // The alert connection's safety net (re-arms the foreground service).
    implementation("androidx.work:work-runtime-ktx:2.9.1")

    testImplementation("junit:junit:4.13.2")
}
