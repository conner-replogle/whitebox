// WhiteboxKit for Android: everything the app needs that isn't UI, WebRTC or
// Android itself. Keys, sealed boxes, the v2 wire protocol, pairing links and
// the hub connection. Plain Kotlin/JVM, so `./gradlew :kit:test` runs on the
// host against the golden fixtures and the Rust/Swift crypto vectors.
plugins {
    id("org.jetbrains.kotlin.jvm")
}

kotlin {
    jvmToolchain(17)
}

dependencies {
    api("org.jetbrains.kotlinx:kotlinx-serialization-json:1.6.3")
    api("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.9.0")
    api("com.squareup.okhttp3:okhttp:4.12.0")

    testImplementation("junit:junit:4.13.2")
}

tasks.test {
    // The fixtures live at the repository root (../proto/fixtures).
    systemProperty("whitebox.fixtures", rootProject.file("../proto/fixtures").absolutePath)
}
