//! On Windows, Vulkan's import library comes from the SDK, and the loader
//! itself (vulkan-1.dll, part of the graphics driver) is only looked for
//! when the graphics card is used: the program starts without it.
fn main() {
    println!("cargo:rerun-if-env-changed=VULKAN_SDK");
    let windows = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    if !windows || std::env::var_os("CARGO_FEATURE_VULKAN").is_none() {
        return;
    }
    let sdk = std::env::var("VULKAN_SDK").expect("VULKAN_SDK: where the Vulkan SDK is installed");
    println!("cargo:rustc-link-search=native={}", std::path::Path::new(&sdk).join("Lib").display());
    println!("cargo:rustc-link-lib=delayimp");
    println!("cargo:rustc-link-arg-bins=/DELAYLOAD:vulkan-1.dll");
}
