// Flutter's Linux engine exports parts of its own stack unwinder. The dynamic linker would mix
// those with ours and crash on the first backtrace or panic, so the library gets a private copy.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") != "linux" || var("CARGO_CFG_TARGET_ENV") != "gnu" {
        return;
    }
    let cc = match (var("TARGET") == var("HOST"), var("CARGO_CFG_TARGET_ARCH").as_str()) {
        (true, _) => "cc".to_string(),
        (false, arch) => format!("{arch}-linux-gnu-gcc"),
    };
    let out = std::process::Command::new(&cc).arg("-print-file-name=libgcc_eh.a").output().expect("a C compiler is needed");
    let path = std::path::PathBuf::from(String::from_utf8(out.stdout).expect("compiler path").trim());
    let dir = path.parent().filter(|d| d.is_absolute()).expect("libgcc_eh.a comes with gcc");
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=static:-bundle=gcc_eh");
    for name in ["Backtrace", "GetIP", "GetIPInfo", "RaiseException", "Resume", "GetLanguageSpecificData", "GetRegionStart", "SetGR", "SetIP", "DeleteException", "GetCFA", "FindEnclosingFunction", "GetTextRelBase", "GetDataRelBase"] {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-u,_Unwind_{name}");
    }
}
