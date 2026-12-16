use std::path::Path;

fn main() {
    ceri_build::embed("frontend/dist");
    ceri_build::resources(ceri_build::Resources {
        icon: Some(Path::new("icons/icon.ico")),
        ..Default::default()
    });
    // pack the pie's relative relocations as DT_RELR: as .rela.dyn they take 24 bytes each,
    // about 1.4 MB that ld.so reads on every launch. glibc loads RELR from 2.36 and the linker
    // adds a GLIBC_ABI_DT_RELR version need, so an older loader refuses the binary outright;
    // the shipped linux build already needs glibc 2.39
    let target = |key: &str| std::env::var(key).unwrap_or_default();
    if target("CARGO_CFG_TARGET_OS") == "linux" && target("CARGO_CFG_TARGET_ENV") == "gnu" {
        println!("cargo:rustc-link-arg-bins=-Wl,-z,pack-relative-relocs");
    }
}
