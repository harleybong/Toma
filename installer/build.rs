//! Manifesto de controles comuns versão 6 e carga embutida.
//!
//! A carga completa, Toma.exe, ffmpeg.exe, licença, LEIA-ME e
//! ícone, entra comprimida no instalador. Origem da carga, em
//! ordem: variável TOMA_PAYLOAD_DIR, pasta payload ao lado do
//! repositório e dist/pacote/Toma-1.1.0. No CI Windows, a etapa
//! anterior monta a carga nessa pasta, baixando o ffmpeg
//! oficial, e só então compila o instalador. Sem carga, o
//! instalador nasce vazio e usa os arquivos ao lado dele, com
//! erro honesto se não houver nada.

use std::io::Write;
use std::path::PathBuf;

const FILES: &[&str] = &[
    "Toma.exe",
    "ffmpeg.exe",
    "FFMPEG-LICENSE.txt",
    "NNNOISELESS-LICENSE.txt",
    "FILTROVOZ-LICENSE.txt",
    "LEIA-ME.txt",
    "toma-icone.png",
];

fn payload_dir() -> Option<PathBuf> {
    println!("cargo:rerun-if-env-changed=TOMA_PAYLOAD_DIR");
    if let Ok(dir) = std::env::var("TOMA_PAYLOAD_DIR") {
        let path = PathBuf::from(dir);
        if path.join("Toma.exe").exists() {
            return Some(path);
        }
    }
    for candidate in ["../payload", "../dist/pacote/Toma-1.1.0"] {
        let path = PathBuf::from(candidate);
        if path.join("Toma.exe").exists() && path.join("ffmpeg.exe").exists() {
            return Some(path);
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-changed=manifest.xml");
    println!("cargo:rerun-if-changed=manifest.rc");
    println!("cargo:rerun-if-changed=../assets/toma.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let _ = embed_resource::compile("manifest.rc", embed_resource::NONE);
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let dir = payload_dir();
    for name in FILES {
        let dest = out.join(format!("{name}.gz"));
        let source = dir.as_ref().map(|d| d.join(name));
        match source {
            Some(path) if path.exists() => {
                println!("cargo:rerun-if-changed={}", path.display());
                let data = std::fs::read(&path).expect("ler arquivo da carga");
                let file = std::fs::File::create(&dest).expect("criar carga comprimida");
                let mut encoder = flate2::write::GzEncoder::new(file, flate2::Compression::new(6));
                encoder.write_all(&data).expect("comprimir carga");
                encoder.finish().expect("fechar carga comprimida");
            }
            _ => {
                std::fs::write(&dest, []).expect("carga vazia");
            }
        }
    }
}
