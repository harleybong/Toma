//! Manifesto de controles comuns versão 6 no executável
//! Windows. Sem ele o GPUI nem abre, TaskDialogIndirect só
//! existe no comctl32 v6, lição do protótipo do Farol.

fn main() {
    println!("cargo:rerun-if-changed=manifest.xml");
    println!("cargo:rerun-if-changed=manifest.rc");
    println!("cargo:rerun-if-changed=assets/toma.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let _ = embed_resource::compile("manifest.rc", embed_resource::NONE);
    }
}
