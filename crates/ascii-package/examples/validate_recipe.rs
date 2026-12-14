//! Validates a library recipe directory against the engine's own package contracts.
//!
//! A recipe's `manifest-source.json` is a strict v1 manifest without the computed `sha256` and
//! `size` of each asset. This tool reads every declared asset, fills those two fields from the
//! actual bytes, and then runs `validate_manifest` (with the measured inventory), `validate_scene`,
//! `validate_graph` and `validate_scene_features`, and derives the compatibility facts. It is a
//! read-only validator, not the packer: it writes nothing and builds no archive.
//!
//! ```text
//! cargo run -p ascii-package --example validate_recipe -- <recipe-dir>
//! ```

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;

use ascii_package::{
    AssetInventory, InventoryEntry, PackageFacts, Source, validate_graph, validate_manifest,
    validate_portable_path, validate_scene, validate_scene_features,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn main() -> Result<(), Box<dyn Error>> {
    let directory = std::env::args()
        .nth(1)
        .ok_or("usage: validate_recipe <recipe-dir>")?;
    let directory = Path::new(&directory);
    let mut source: Value =
        serde_json::from_slice(&fs::read(directory.join("manifest-source.json"))?)?;
    let mut inventory = AssetInventory::default();
    let assets = source["assets"]
        .as_array_mut()
        .ok_or("manifest-source.json has no assets array")?;
    let mut digests = BTreeMap::new();
    for asset in assets.iter_mut() {
        let object = asset.as_object_mut().ok_or("asset must be an object")?;
        if object.contains_key("sha256") || object.contains_key("size") {
            return Err("manifest-source assets must not carry computed sha256/size".into());
        }
        let path = object["path"]
            .as_str()
            .ok_or("asset path must be a string")?
            .to_owned();
        validate_portable_path(path.as_bytes()).map_err(|error| format!("{path}: {error:?}"))?;
        let bytes = fs::read(directory.join(&path))?;
        let sha256 = hex(&bytes);
        let size = u64::try_from(bytes.len())?;
        object.insert("sha256".into(), Value::from(sha256.clone()));
        object.insert("size".into(), Value::from(size));
        if let Some((parent, _)) = path.rsplit_once('/') {
            inventory.directories.insert(parent.to_owned());
        }
        inventory.assets.insert(
            path.clone(),
            InventoryEntry {
                size,
                sha256: sha256.clone(),
            },
        );
        digests.insert(path, (sha256, size));
    }
    let strict = serde_json::to_vec_pretty(&source)?;
    let validated = validate_manifest(&strict, &inventory)?;
    let manifest = &validated.manifest;
    let Source::Scene { path } = &manifest.source else {
        return Err("only scene recipes are supported by this validator".into());
    };
    let scene = validate_scene(&fs::read(directory.join(path))?)?;
    let order = validate_graph(&scene).map_err(|error| error.to_string())?;
    validate_scene_features(&scene, manifest).map_err(|error| error.to_string())?;
    let facts = PackageFacts::from_manifest(manifest, Some(&scene), &"0".repeat(64));
    println!("PASS {} {}", manifest.id, manifest.version);
    println!("scene_version {}", scene.scene_version);
    println!("graph_order {}", order.join(","));
    println!(
        "features declared={} implied={}",
        manifest.engine.features_required.join(","),
        facts
            .implied_features
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(",")
    );
    println!("strict_manifest_sha256 {}", hex(&strict));
    for (path, (sha256, size)) in digests {
        println!("asset {sha256} {size} {path}");
    }
    Ok(())
}
