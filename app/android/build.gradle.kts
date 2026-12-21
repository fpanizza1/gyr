import java.util.Properties

plugins {
    id("com.android.application") version "8.10.1"
    id("org.jetbrains.kotlin.android") version "2.1.20"
    // Reads google-services.json (the Firebase project): FCM's sender, app id and API key.
    id("com.google.gms.google-services") version "4.4.2"
}

// From android/build.sh: Rune's Kotlin host sources (in the Cargo checkout of the rune crate) and the
// directory holding lib/<abi>/libgyr.so.
val runeKotlin: String = providers.gradleProperty("gyr.runeKotlin").get()
val jniDir: String = providers.gradleProperty("gyr.jniLibs").get()
val iconRes = layout.buildDirectory.dir("icon-res")

// Keep the Android manifest version in lockstep with the app version in Cargo.toml.
val appVersion = file("../Cargo.toml").readLines()
    .first { it.startsWith("version = \"") }
    .substringAfter("version = \"")
    .substringBefore("\"")
val appVersionCode = appVersion.split(".").let { (major, minor, patch) ->
    major.toInt() * 10_000 + minor.toInt() * 100 + patch.toInt()
}

// The release key, kept outside the repo: a properties file (storeFile, storePassword, keyAlias,
// keyPassword) at GYR_KEYSTORE_PROPERTIES, else ~/.gyr/keystore.properties. Without one,
// release builds are signed with the shared debug key, which anyone can sign an "update" with: fine
// for trying a build, never for an APK you hand out.
val keystoreProps = Properties().apply {
    val path = System.getenv("GYR_KEYSTORE_PROPERTIES")
        ?: "${System.getProperty("user.home")}/.gyr/keystore.properties"
    val f = file(path)
    if (f.isFile) f.inputStream().use { load(it) }
}
val hasReleaseKey = keystoreProps.getProperty("storeFile") != null

android {
    namespace = "app.gyr"
    compileSdk = 35
    defaultConfig {
        applicationId = "app.gyr"
        minSdk = 26
        targetSdk = 35
        versionCode = appVersionCode
        versionName = appVersion
    }
    sourceSets["main"].apply {
        manifest.srcFile("AndroidManifest.xml")
        java.srcDirs("src", runeKotlin)
        res.srcDirs("res", iconRes)
        jniLibs.srcDirs(jniDir)
    }
    signingConfigs {
        if (hasReleaseKey) {
            create("release") {
                storeFile = file(keystoreProps.getProperty("storeFile"))
                storePassword = keystoreProps.getProperty("storePassword")
                keyAlias = keystoreProps.getProperty("keyAlias")
                keyPassword = keystoreProps.getProperty("keyPassword")
            }
        }
    }
    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = signingConfigs.getByName(if (hasReleaseKey) "release" else "debug")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    packaging {
        // build.sh already strips the library.
        jniLibs.keepDebugSymbols += "**/libgyr.so"
        jniLibs.useLegacyPackaging = false
    }
    lint {
        checkReleaseBuilds = false
    }
}

kotlin {
    compilerOptions {
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
    }
}

dependencies {
    implementation(platform("com.google.firebase:firebase-bom:33.10.0"))
    implementation("com.google.firebase:firebase-messaging")
}

// The launcher icon, from the shared assets/icon.png.
val copyIcon by tasks.registering(Copy::class) {
    from(rootProject.file("../assets/icon.png")) { rename { "ic_launcher.png" } }
    into(iconRes.map { it.dir("mipmap-xxxhdpi") })
}
tasks.named("preBuild") { dependsOn(copyIcon) }
