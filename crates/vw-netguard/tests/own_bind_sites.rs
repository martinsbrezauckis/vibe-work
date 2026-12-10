//! Every TCP listener the product binds is one of Vibe Work's own ports: product code (every crate's `src/` and the
//! app's `src/`, test modules and test files left out) binds a TCP listener only through
//! `vw_netguard::listeners::bind_own` / `bind_own_tokio`, which put the port in the own-listener set before the
//! listener is handed out. The guard's own listeners register themselves (`guard.rs`, `listeners::set`); a free-port
//! probe that closes the socket at once is not a listener. A new `TcpListener::bind` anywhere else fails here, so a
//! new server cannot be left reachable (or asked about) from a web page.
//!
//! PREDICT (before the bind sites moved to `bind_own*`): fails listing the page server, Debug API, key proxy, agent
//! tools endpoint, process tracker and single-instance listeners, each with its own `TcpListener::bind`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

/// Files whose binds are allowed, with the reason.
const ALLOWED: &[(&str, &str)] = &[
    (
        "crates/vw-netguard/src/listeners.rs",
        "the own-listener helper itself",
    ),
    (
        "crates/vw-netguard/src/guard.rs",
        "the guard's shared and store listeners (registered through listeners::set)",
    ),
    (
        "crates/vw-procmon/src/leases.rs",
        "a free-port probe: the socket is dropped at once, never accepts",
    ),
];

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" && name != "target" {
                rust_files(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs")
            && !name.ends_with("_tests.rs")
            && name != "tests.rs"
            && !name.starts_with("test_")
        {
            out.push(path);
        }
    }
}

// One rule for what is a test module, shared with the other source scans (tests/public/fixtures/rust_runtime_text_cases.json).
#[path = "../../../tests/public/rust/tests/common/runtime_text.rs"]
mod runtime_text;

/// The product lines of a source file (1-based numbers, non-blank): a module gated by a `cfg` that holds only under
/// `cargo test` is left out from its attribute to its closing brace, whatever else the `cfg` names
/// (`all(test, unix)`); the code after it stays. `#[cfg(test)] mod name;` declarations cut nothing.
fn product_lines(text: &str) -> Vec<(usize, String)> {
    runtime_text::runtime_lines(text)
}

#[test]
fn model_api_fixture_is_excluded_only_while_reached_through_test_modules() {
    let root = workspace();
    let choices =
        std::fs::read_to_string(root.join("crates/vw-core-api/src/model_choices.rs")).unwrap();
    let runtime =
        std::fs::read_to_string(root.join("crates/vw-core-api/src/model_choices/runtime_tests.rs"))
            .unwrap();
    let unlock = std::fs::read_to_string(
        root.join("crates/vw-core-api/src/model_choices/unlock_runtime_tests.rs"),
    )
    .unwrap();
    assert!(
        choices.contains("#[cfg(test)]\nmod runtime_tests;")
            || choices.contains("#[cfg(all(test, unix))]\nmod runtime_tests;")
    );
    assert!(runtime.contains("mod unlock_runtime_tests;"));
    assert!(unlock.contains("#[path = \"unlock_model_api_tests.rs\"]\nmod model_api;"));
    let fixture = root.join("crates/vw-core-api/src/model_choices/unlock_model_api_tests.rs");
    assert!(fixture.is_file());
    // A future product module must not import this conventionally named test file.
    let mut pending = vec![root.join("crates/vw-core-api/src")];
    let mut imports = Vec::new();
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                if text.contains("unlock_model_api_tests.rs")
                    || text.contains("mod unlock_model_api_tests")
                {
                    imports.push(path);
                }
            }
        }
    }
    assert_eq!(
        imports,
        [root.join("crates/vw-core-api/src/model_choices/unlock_runtime_tests.rs")]
    );
    let mut files = Vec::new();
    rust_files(&root.join("crates/vw-core-api/src"), &mut files);
    assert!(
        !files.contains(&fixture),
        "test-only model API fixture was scanned as product"
    );
}

#[test]
fn raw_product_bind_remains_visible_to_the_scanner() {
    let root = workspace();
    let product = root.join("crates/vw-netguard/src/serve.rs");
    let mut files = Vec::new();
    rust_files(&root.join("crates/vw-netguard/src"), &mut files);
    assert!(files.contains(&product));
    let lines = product_lines("let listener = TcpListener::bind(\"127.0.0.1:0\");");
    assert_eq!(lines.len(), 1);
    assert!(lines[0].1.contains("Listener::bind("));
}

#[test]
fn a_test_module_gated_by_more_than_plain_cfg_test_is_not_product_text() {
    let bind = "let listener = TcpListener::bind(\"127.0.0.1:0\");";
    let source = format!(
        "fn serve() {{}}\n#[cfg(all(test, unix))]\nmod tests {{\n    fn t() {{ {bind} }}\n}}\nfn later() {{ {bind} }}\n"
    );
    let found: Vec<usize> = product_lines(&source)
        .into_iter()
        .filter(|(_, line)| line.contains("Listener::bind("))
        .map(|(number, _)| number)
        .collect();
    assert_eq!(
        found,
        [6],
        "the module's bind is test text; the bind after it is product text"
    );
}

/// The lines with a raw TCP bind of a source file as the guard reads it.
fn bind_lines(source: &str) -> Vec<usize> {
    product_lines(source)
        .into_iter()
        .filter(|(_, line)| line.contains("Listener::bind("))
        .map(|(number, _)| number)
        .collect()
}

#[test]
fn a_bind_in_a_shipped_module_is_found_whatever_comment_or_string_surrounds_the_test_gate() {
    // Forms the first shared rule could be made to read wrongly (found in review of the first version): each of them hid
    // a shipped module's bind from this guard.
    let shipped = "mod shipped {\n    fn serve() { let _ = std::net::TcpListener::bind(\"127.0.0.1:0\"); }\n}\n";
    let forms = [
        ("commented cfg", "// #[cfg(test)]\n".to_owned()),
        (
            "raw string cfg",
            "const NOTE: &str = r#\"\n#[cfg(test)]\nmod fake {\n\"#;\n".to_owned(),
        ),
        (
            "comment after the real test closer",
            "#[cfg(test)]\nmod tests {\n    fn sample() {}\n} // tests\n".to_owned(),
        ),
        (
            "text that cannot be tokenised",
            "#[cfg(test)]\nmod tests {\n}\nconst OPEN: &str = \"never closed;\n".to_owned(),
        ),
    ];
    for (name, prefix) in forms {
        let found = bind_lines(&format!("{prefix}{shipped}"));
        assert_eq!(
            found.len(),
            1,
            "{name}: the shipped module's bind must be read: {found:?}"
        );
    }
}

/// The forms found in a second review of the shared rule: text shaped like a test gate that is not one,
/// or may not be one in a normal build. `{body}` is a function whose only call is the guarded call.
fn ungated_forms(body: &str) -> [(&'static str, String); 8] {
    [
        (
            "macro that strips the cfg and emits the module",
            format!(
                "macro_rules! strip_cfg {{ (#[cfg(test)] $item:item) => {{ $item }}; }}\nstrip_cfg! {{\n    #[cfg(test)]\n    mod shipped {{\n        {body}\n    }}\n}}\n"
            ),
        ),
        (
            "parenthesised macro invocation",
            format!(
                "strip_cfg!(\n    #[cfg(test)]\n    mod shipped {{\n        {body}\n    }}\n);\n"
            ),
        ),
        (
            "macro_rules body",
            format!(
                "macro_rules! emit {{\n    () => {{\n        #[cfg(test)]\n        mod shipped {{\n            {body}\n        }}\n    }};\n}}\n"
            ),
        ),
        (
            "cfg_attr before the cfg",
            format!(
                "#[cfg_attr(not(test), strip_cfg)]\n#[cfg(test)]\nmod shipped {{\n    {body}\n}}\n"
            ),
        ),
        (
            "cfg_attr on the module",
            format!(
                "#[cfg(test)]\n#[cfg_attr(unix, path = \"x.rs\")]\nmod shipped {{\n    {body}\n}}\n"
            ),
        ),
        (
            "inner cfg(test) in a module",
            format!("mod outer {{\n    #![cfg(test)]\n    {body}\n}}\n"),
        ),
        (
            "attribute macro on the enclosing module",
            format!(
                "#[strip_all_cfg]\nmod outer {{\n    #[cfg(test)]\n    mod shipped {{\n        {body}\n    }}\n}}\n"
            ),
        ),
        (
            "module in a function body",
            format!(
                "fn build() {{\n    #[cfg(test)]\n    mod shipped {{\n        {body}\n    }}\n}}\n"
            ),
        ),
    ]
}

#[test]
fn a_bind_that_a_macro_or_an_uncertain_attribute_may_have_ungated_is_still_found() {
    let body = "fn serve() { let _ = std::net::TcpListener::bind(\"127.0.0.1:0\"); }";
    for (name, source) in ungated_forms(body) {
        let found = bind_lines(&source);
        assert_eq!(
            found.len(),
            1,
            "{name}: the module may be compiled in a normal build, so its bind must be read: {found:?}"
        );
    }
}

#[test]
fn a_bind_in_a_real_test_module_with_a_comment_after_its_closing_brace_is_still_left_out() {
    let source = "#[cfg(test)]\nmod tests {\n    fn t() { let _ = TcpListener::bind(\"127.0.0.1:0\"); }\n} // tests\nfn shipped() {}\n";
    assert_eq!(
        bind_lines(source),
        Vec::<usize>::new(),
        "a bind in a real test module is test text, whatever follows its closing brace"
    );
}

#[test]
fn the_shared_cases_give_the_same_product_lines_in_every_scan() {
    let path = workspace().join("tests/public/fixtures/rust_runtime_text_cases.json");
    let cases: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let cases = cases["cases"].as_array().unwrap();
    assert!(cases.len() >= 10, "the shared case list moved or shrank");
    for case in cases {
        let expected: Vec<u64> = case["runtimeLines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|number| number.as_u64().unwrap())
            .collect();
        let found: Vec<u64> = product_lines(case["source"].as_str().unwrap())
            .iter()
            .filter(|(_, line)| !line.trim().is_empty())
            .map(|(number, _)| u64::try_from(*number).unwrap())
            .collect();
        assert_eq!(found, expected, "{}", case["name"].as_str().unwrap());
    }
}

#[test]
fn every_product_tcp_listener_binds_through_the_own_listener_helper() {
    let root = workspace();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(root.join("crates")).unwrap().flatten() {
        rust_files(&entry.path().join("src"), &mut files);
    }
    rust_files(&root.join("app/src"), &mut files);
    assert!(
        files.len() > 100,
        "source tree not found under {}",
        root.display()
    );
    let mut found = Vec::new();
    for file in files {
        let relative = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if ALLOWED.iter().any(|(path, _)| *path == relative) {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for (number, line) in product_lines(&text) {
            if line.contains("Listener::bind(") && !line.trim_start().starts_with("//") {
                found.push(format!("{relative}:{number}: {}", line.trim()));
            }
        }
    }
    assert!(
        found.is_empty(),
        "product listeners bound outside vw_netguard::listeners::bind_own*: a web page could reach them, or the \
         person would be asked about them:\n{}",
        found.join("\n")
    );
}
