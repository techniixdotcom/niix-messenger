plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.android)
}

val niixVersion: String = run {
    val cargo = rootProject.file("../Cargo.toml").readText()
    val section = cargo.substringAfter("[workspace.package]")
    Regex("(?m)^version\\s*=\\s*\"(\\d+)\\.(\\d+)\\.(\\d+)\"").find(section)?.value
        ?.substringAfter('"')?.trimEnd('"')
        ?: error("No workspace version in Cargo.toml")
}
val niixVersionCode: Int = niixVersion.split('.').map { it.toInt() }.let { (major, minor, patch) ->
    require(minor < 100 && patch < 100) { "Version parts after the first must stay below 100" }
    major * 10_000 + minor * 100 + patch
}

android {
    providers.gradleProperty("niixNdkVersion").orNull?.let { ndkVersion = it }
    namespace = "app.niix"
    compileSdk = 36

    defaultConfig {
        applicationId = "app.niix.rs"
        minSdk = 29
        targetSdk = 36
        versionCode = niixVersionCode
        versionName = niixVersion
        ndk {
            abiFilters += setOf("arm64-v8a", "armeabi-v7a")
        }
    }

    signingConfigs {
        val store = System.getenv("NIIX_KEYSTORE")
        if (store != null) {
            create("release") {
                storeFile = file(store)
                storePassword = System.getenv("NIIX_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("NIIX_KEY_ALIAS")
                keyPassword = System.getenv("NIIX_KEY_PASSWORD") ?: System.getenv("NIIX_KEYSTORE_PASSWORD")
            }
        }
    }

    flavorDimensions += "store"
    productFlavors {
        create("full") {
            dimension = "store"
            buildConfigField("boolean", "UPDATES", "true")
        }
        create("play") {
            dimension = "store"
            buildConfigField("boolean", "UPDATES", "false")
        }
        create("fdroid") {
            dimension = "store"
            buildConfigField("boolean", "UPDATES", "false")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfig = signingConfigs.findByName("release")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    androidResources {
        localeFilters += listOf("en", "de", "fr", "es", "it", "ru", "fa", "zh", "ar", "ja", "th", "ko")
        generateLocaleConfig = true
    }

    buildFeatures {
        buildConfig = true
    }

    packaging {
        jniLibs {
            useLegacyPackaging = false
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
    }
}

dependencies {
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.appcompat)
    implementation(libs.androidx.activity.ktx)
    implementation(libs.androidx.lifecycle.runtime.ktx)
    implementation(libs.androidx.recyclerview)
    implementation(libs.androidx.swiperefreshlayout)
    implementation(libs.androidx.drawerlayout)
    implementation(libs.androidx.exifinterface)
    implementation(libs.material)
    implementation(libs.kotlinx.coroutines.android)
    implementation(libs.zxing.core)
    implementation(libs.zxing.embedded)
    implementation("${libs.jna.get()}@aar")
}
