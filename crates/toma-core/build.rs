//! Compila o FiltroVoz, RNNoise original em C com a casca
//! voz.c, junto do núcleo. Pesos embutidos pelo Rust com
//! include_bytes, licença BSD em rn/COPYING preservada.

fn main() {
    let base = std::path::Path::new("vendor/filtrovoz");
    println!("cargo:rerun-if-changed={}", base.display());
    let mut build = cc::Build::new();
    build
        .include(base)
        .include(base.join("rn"))
        .define("USE_WEIGHTS_FILE", None)
        .file(base.join("voz.c"));
    let mut sources: Vec<_> = std::fs::read_dir(base.join("rn"))
        .expect("ler fontes do FiltroVoz")
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().map(|e| e == "c").unwrap_or(false))
        .collect();
    sources.sort();
    for source in sources {
        build.file(source);
    }
    build.compile("filtrovoz");
}
