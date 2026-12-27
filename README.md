# OpenCapture
A small open source screen recorder for Android 10+. Rust encodes H.264 and writes MP4; Kotlin handles permission and UI.

## Get the APK from GitHub
Push to GitHub, open the Actions tab, pick the latest run and download the `OpenCapture-debug` artifact.

## Build locally
Needs Android Studio (SDK 35, NDK), JDK 17 and Rust.

    rustup target add aarch64-linux-android x86_64-linux-android
    cargo install cargo-ndk
    cd rust
    cargo ndk -t arm64-v8a -t x86_64 -P 29 -o ../app/src/main/jniLibs build --release
    cd ..

Then open the folder in Android Studio and press Run. Rebuild the Rust library after editing it.

Audio: none, microphone, internal or both. Resolution: 360p to native, with three bitrates.
Some apps block internal audio capture.

Videos are saved to Movies/OpenCapture, or to a folder you choose.

Orientation can be auto, portrait or landscape. A Quick Settings tile starts and stops recording.

## Not yet included
rotation during recording.

## License
MIT
