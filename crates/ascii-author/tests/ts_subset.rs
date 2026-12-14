//! Probe (temporary).

use ascii_author::{SourceFile, check_module};

#[test]
fn probe() {
    let path = std::env::var("PROBE").unwrap_or_default();
    if path.is_empty() {
        return;
    }
    let source = std::fs::read(&path).unwrap();
    let out = check_module(&source);
    let text = String::from_utf8_lossy(&source).into_owned();
    let file = SourceFile::new("src/scene.ts", &text);
    for d in &out.diagnostics {
        println!("{}", d.render(&file));
    }
    if let Some(module) = &out.module {
        for program in &module.programs {
            println!("{program}");
        }
    }
}
