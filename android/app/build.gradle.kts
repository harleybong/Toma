plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "app.toma.camera"
    compileSdk = 34

    defaultConfig {
        applicationId = "app.toma.camera"
        minSdk = 26
        targetSdk = 34
        versionCode = 12
        versionName = "1.1.7"
    }

    // Assinatura estável obrigatória no release: assembleDebug no CI
    // gerava uma chave debug nova por runner e o Android recusava
    // atualizar por assinatura diferente (app não instalado).
    // Segredos vêm do ambiente, nunca do repositório.
    val keystorePath = System.getenv("KEYSTORE_PATH")
    val keystorePassword = System.getenv("KEYSTORE_PASSWORD")
    val keyAliasValue = System.getenv("KEY_ALIAS")
    val keyPasswordValue = System.getenv("KEY_PASSWORD")
    val hasSigning = !keystorePath.isNullOrBlank() && file(keystorePath).exists() &&
        !keystorePassword.isNullOrBlank() && !keyAliasValue.isNullOrBlank() &&
        !keyPasswordValue.isNullOrBlank()
    signingConfigs {
        if (hasSigning) {
            create("release") {
                storeFile = file(keystorePath!!)
                storePassword = keystorePassword
                keyAlias = keyAliasValue
                keyPassword = keyPasswordValue
            }
        }
    }
    buildTypes {
        release {
            isMinifyEnabled = false
            if (hasSigning) signingConfig = signingConfigs.getByName("release")
        }
    }
    buildFeatures {
        buildConfig = true
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.13.1")
    // Baseline Profile: compila os caminhos de abertura na
    // instalação, abertura mais rápida sem mudar funcionamento.
    implementation("androidx.profileinstaller:profileinstaller:1.4.1")
    implementation("androidx.activity:activity:1.8.0")
    implementation("androidx.lifecycle:lifecycle-runtime:2.6.2")
    val camerax = "1.3.4"
    implementation("androidx.camera:camera-core:$camerax")
    implementation("androidx.camera:camera-camera2:$camerax")
    implementation("androidx.camera:camera-lifecycle:$camerax")
    implementation("androidx.camera:camera-view:$camerax")
    implementation("com.google.zxing:core:3.5.3")
}
