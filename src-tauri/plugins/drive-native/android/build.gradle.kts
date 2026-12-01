import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.library")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "app.feoms.drive"
    compileSdk = 36

    defaultConfig {
        minSdk = 26
        // Set after registering this build's application ID and signing SHA-1 with Google.
        val driveConfigured = providers.gradleProperty("feomsGoogleDriveConfigured").orNull == "true"
        buildConfigField("boolean", "GOOGLE_DRIVE_CONFIGURED", driveConfigured.toString())
    }

    buildFeatures {
        buildConfig = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }
}

kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_1_8
    }
}

dependencies {
    implementation(project(":tauri-android"))
    implementation("androidx.activity:activity:1.10.1")
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("com.google.android.gms:play-services-auth:22.0.0")
}
