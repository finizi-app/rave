// Tesseract is C++: with the `ocr` feature the binary links the C++ runtime
// (the static libtesseract does not say so itself). As a link argument, so
// it comes after the static libraries on the linker's command line: a
// library flag would go before them, where `--as-needed` drops it.
//
// The migrations are embedded by refinery's embed_migrations!, a macro that
// reads the directories without telling Cargo: watching them here rebuilds the
// crate when a migration is added or changed, instead of embedding a stale set.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=migrations_server");
    if std::env::var_os("CARGO_FEATURE_OCR").is_some() {
        println!("cargo:rustc-link-arg=-lstdc++");
    }
}
