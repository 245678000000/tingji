fn main() {
    link_clang_runtime_on_macos();
    tauri_build::build()
}

/// whisper.cpp 的 Metal 后端用 `@available` 检查系统版本，编译后会引用
/// clang 运行时里的 `___isPlatformVersionAtLeast`。rustc 链接时带
/// `-nodefaultlibs`，不会自动链 libclang_rt.osx.a，release 构建因此报
/// "Undefined symbols"。这里显式把它加进链接。
fn link_clang_runtime_on_macos() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let Ok(out) = std::process::Command::new("xcrun")
        .args(["clang", "--print-resource-dir"])
        .output()
    else {
        println!("cargo:warning=xcrun 不可用，跳过 clang 运行时链接");
        return;
    };
    let dir = std::path::PathBuf::from(String::from_utf8_lossy(&out.stdout).trim())
        .join("lib/darwin");
    if dir.join("libclang_rt.osx.a").exists() {
        println!("cargo:rustc-link-search=native={}", dir.display());
        println!("cargo:rustc-link-lib=static=clang_rt.osx");
    } else {
        println!("cargo:warning=未找到 libclang_rt.osx.a: {}", dir.display());
    }
}
