// The DLL's exports are those of Windows' own xinput1_4.dll (own_radio.def), so that it can sit
// beside larp.exe as xinput1_4.dll and pass every call on.
fn main() {
    let def = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("own_radio.def");
    println!("cargo:rerun-if-changed={}", def.display());
    println!("cargo:rustc-cdylib-link-arg=/DEF:{}", def.display());
}
