//! Находит GTK через pkg-config и прописывает rpath на его библиотеки, чтобы
//! приложение запускалось без DYLD_LIBRARY_PATH (GTK из conda-forge, Homebrew
//! или системный — неважно). Префикс GTK также передаётся в программу:
//! оттуда берутся иконки и схемы (XDG_DATA_DIRS).
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG");
    let pc = std::env::var("PKG_CONFIG").unwrap_or_else(|_| "pkg-config".into());
    let var = |v: &str| {
        Command::new(&pc)
            .args(["--variable", v, "gtk4"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    };
    if let Some(libdir) = var("libdir") {
        if cfg!(target_os = "macos") || cfg!(target_os = "linux") {
            println!("cargo:rustc-link-arg=-Wl,-rpath,{libdir}");
        }
    }
    if let Some(prefix) = var("prefix") {
        println!("cargo:rustc-env=MDAT_GTK_PREFIX={prefix}");
    }
}
