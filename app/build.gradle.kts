plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}
android {
    namespace = "org.opencapture.recorder"
    compileSdk = 35
    defaultConfig {
        applicationId = "io.github.damarling.opencapture"
        minSdk = 29
        targetSdk = 35
        versionCode = 5
        versionName = "0.3.2"
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
}
