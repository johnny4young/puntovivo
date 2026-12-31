//! Embeds the Drizzle migrations, so a till can build its database without Node.

use std::path::Path;
use std::{env, fs};

fn main() {
    let dir = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap())
        .join("../../../packages/server/src/db/migrations");
    let journal_path = dir.join("meta/_journal.json");
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed={}", journal_path.display());

    let journal: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&journal_path).unwrap()).unwrap();
    let mut list = String::from("&[\n");
    for entry in journal["entries"].as_array().unwrap() {
        let tag = entry["tag"].as_str().unwrap();
        let when = entry["when"].as_i64().unwrap();
        let sql = dir.join(format!("{tag}.sql"));
        list += &format!("({when}, {tag:?}, include_str!({sql:?})),\n");
    }
    list.push(']');
    fs::write(
        Path::new(&env::var("OUT_DIR").unwrap()).join("migrations.rs"),
        list,
    )
    .unwrap();
}
