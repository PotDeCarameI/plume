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
        // Icone de l'exe, compilee par windres (fourni avec MinGW).
        let (rc, obj) = (dir.join("plume.rc"), dir.join("plume.o"));
        let ico = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets/plume.ico");
        std::fs::write(&rc, format!("1 ICON \"{}\"\n", ico.display().to_string().replace('\\', "/"))).unwrap();
        let ok = std::process::Command::new("windres").arg(&rc).arg("-o").arg(&obj).status();
        if ok.is_ok_and(|s| s.success()) {
            println!("cargo:rustc-link-arg={}", obj.display());
        } else {
            println!("cargo:warning=windres introuvable : exe sans icone");
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/plume.ico");
}
