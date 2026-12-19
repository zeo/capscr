use std::path::Path;

fn main() {
    ceri_build::embed("frontend/dist");
    ceri_build::resources(ceri_build::Resources {
        icon: Some(Path::new("icons/icon.ico")),
        ..Default::default()
    });
    // link a fixed-address executable: as a pie, ld.so rebases about 57,800 pointers in
    // .data.rel.ro (panic locations, vtables, string tables) at every launch, which turns that
    // whole 1 MiB section into private memory for the life of the process. at a fixed address
    // the linker writes the final pointers and the section stays clean, shared file pages.
    // the cost is the executable image's own aslr; libraries, heap, stacks and wasm code
    // stay randomized
    let target = |key: &str| std::env::var(key).unwrap_or_default();
    if target("CARGO_CFG_TARGET_OS") == "linux" && target("CARGO_CFG_TARGET_ENV") == "gnu" {
        println!("cargo:rustc-link-arg-bins=-no-pie");
    }
}
