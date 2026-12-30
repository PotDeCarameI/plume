use embed_manifest::{embed_manifest, manifest::DpiAwareness, new_manifest};

fn main() {
    embed_manifest(new_manifest("Plume").dpi_awareness(DpiAwareness::PerMonitorV2)).expect("manifeste");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        // Certains MinGW ajoutent leur propre manifeste, qui entre en conflit avec le notre :
        // on le masque par un objet COFF x86-64 vide place en tete du chemin de recherche.
        let dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("gcc");
        std::fs::create_dir_all(&dir).unwrap();
        let mut coff = [0u8; 20];
        coff[..2].copy_from_slice(&0x8664u16.to_le_bytes());
        std::fs::write(dir.join("default-manifest.o"), coff).unwrap();
        println!("cargo:rustc-link-arg=-B{}", dir.display());
    }
    println!("cargo:rerun-if-changed=build.rs");
}
