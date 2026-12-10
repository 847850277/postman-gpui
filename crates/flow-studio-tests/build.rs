use std::{env, fs, path::PathBuf};
fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("../../src/app/postman_app/flows")
        .canonicalize()
        .unwrap();
    let module = |name: &str, file: &str| format!("#[path = {:?}] mod {name};\n", root.join(file));
    let mut source = String::from("mod flows {\n");
    for name in ["document", "model", "request_source"] {
        source.push_str(&module(name, &format!("{name}.rs")));
    }
    source.push_str("mod execution {\n");
    for name in ["model", "results", "message", "multi"] {
        source.push_str(&module(name, &format!("execution/{name}.rs")));
    }
    source.push_str("use model::{Run,Status}; use message::Message; use tokio::sync::{mpsc,oneshot};\nmod tests {\nuse super::*; use postman_flow::{multi::MultiSession,parse_flow_yaml,FlowDocument}; use postman_http::{HttpResponse,HttpError}; use std::time::Duration;\n");
    for name in ["support", "worker", "multi", "results"] {
        source.push_str(&module(name, &format!("execution/tests/{name}.rs")));
    }
    source.push_str("use support::*;\n} } }\n");
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("sources.rs"),
        source,
    )
    .unwrap();
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", root.display());
}
