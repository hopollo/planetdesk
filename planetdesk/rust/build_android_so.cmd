@echo off
rem Rebuilds the Android controller library (libplanetdesk_client.so) with the
rem release profile. Copy the output into
rem app\android\app\src\main\jniLibs\arm64-v8a\ afterwards.
set "SDK=%LOCALAPPDATA%\Android\Sdk"
set "NDKROOT=%SDK%\ndk\28.2.13676358"
set "NDKBIN=%NDKROOT%\toolchains\llvm\prebuilt\windows-x86_64\bin"
set "CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=%NDKBIN%\aarch64-linux-android30-clang.cmd"
set "CC_aarch64-linux-android=%NDKBIN%\aarch64-linux-android30-clang.cmd"
set "CXX_aarch64-linux-android=%NDKBIN%\aarch64-linux-android30-clang++.cmd"
set "AR_aarch64-linux-android=%NDKBIN%\llvm-ar.exe"
set "ANDROID_NDK_HOME=%NDKROOT%"
set "ANDROID_NDK_ROOT=%NDKROOT%"
set "CMAKE_GENERATOR=Ninja"
set "CMAKE_MAKE_PROGRAM=%SDK%\cmake\3.22.1\bin\ninja.exe"
cargo build --release --target aarch64-linux-android -p planetdesk-client
