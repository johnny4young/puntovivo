//! Checks this crate against the schema the Drizzle migrations build, so a column that
//! only exists in a hand-written test fixture cannot reach a query.

mod common;

use std::fs;

use common::{migrated_db, repo_path};

/// String literals of the non-test part of a source file, with their line numbers.
fn string_literals(source: &str) -> Vec<(usize, String)> {
    let source = source.split("#[cfg(test)]\nmod ").next().unwrap();
    let mut found = Vec::new();
    let mut rest = source;
    while let Some(at) = rest.find(['"', '/', '\'']) {
        let tail = &rest[at..];
        if tail.starts_with("//") {
            rest = tail.split_once('\n').map_or("", |(_, after)| after);
            continue;
        }
        if tail.starts_with("'\"'") || tail.starts_with("'\\\"'") {
            rest = &tail[tail[1..].find('\'').unwrap() + 2..];
            continue;
        }
        if !tail.starts_with('"') {
            rest = &tail[1..];
            continue;
        }
        let line = source[..source.len() - tail.len()].matches('\n').count() + 1;
        let body = &tail[1..];
        if rest[..at].ends_with("r#") {
            let (raw, after) = body.split_once("\"#").unwrap();
            found.push((line, raw.to_string()));
            rest = after;
            continue;
        }
        let mut text = String::new();
        let mut chars = body.char_indices().peekable();
        let mut end = body.len();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    end = i + 1;
                    break;
                }
                '\\' => match chars.next() {
                    Some((_, '\n')) => while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {},
                    Some((_, 'n')) => text.push('\n'),
                    Some((_, other)) => text.push(other),
                    None => {}
                },
                _ => text.push(c),
            }
        }
        found.push((line, text));
        rest = &body[end..];
    }
    found
}

fn is_statement(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let first = words.next().unwrap_or_default();
    // `{` marks a `format!` template, whose fragments are only known at run time.
    words.next().is_some()
        && !text.contains('{')
        && ["SELECT", "INSERT", "UPDATE", "DELETE", "WITH"].contains(&first)
}

#[test]
fn literal_sql_matches_the_migrated_schema() {
    let conn = migrated_db();
    let mut checked = 0;
    let mut broken = Vec::new();
    for entry in fs::read_dir(repo_path("rust/crates/pv-db/src")).unwrap() {
        let path = entry.unwrap().path();
        for (line, sql) in string_literals(&fs::read_to_string(&path).unwrap()) {
            if !is_statement(&sql) {
                continue;
            }
            checked += 1;
            if let Err(e) = conn.prepare(&sql) {
                let file = path.file_name().unwrap().to_string_lossy();
                broken.push(format!("{file}:{line}: {e}"));
            }
        }
    }
    assert!(checked > 400, "only {checked} statements were found");
    assert!(broken.is_empty(), "{}", broken.join("\n"));
}
