use std::fmt::Write;
use std::path::Path;
use std::{env, fs};

fn main() {
    println!("cargo:rerun-if-changed=web/dist");
    println!("cargo:rerun-if-changed=migrations");
    let dist = Path::new("web/dist");
    let index = dist.join("index.html");
    let mut source = String::new();
    if index.is_file() {
        let index = index.canonicalize().expect("resolve dashboard index");
        writeln!(
            source,
            "const INDEX: Option<&str> = Some(include_str!({index:?}));"
        )
        .unwrap();
        source.push_str("const ASSETS: &[(&str, &[u8])] = &[\n");
        let mut entries: Vec<_> = fs::read_dir(dist.join("assets"))
            .expect("read built dashboard assets")
            .collect::<Result<_, _>>()
            .expect("list built dashboard assets");
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            if entry
                .file_type()
                .expect("inspect dashboard asset")
                .is_file()
            {
                let path = entry
                    .path()
                    .canonicalize()
                    .expect("resolve dashboard asset");
                let name = entry.file_name().into_string().expect("UTF-8 asset name");
                writeln!(source, "    ({name:?}, include_bytes!({path:?})),").unwrap();
            }
        }
        source.push_str("];\n");
    } else {
        assert_ne!(
            env::var("PROFILE").as_deref(),
            Ok("release"),
            "Build the dashboard first: npm --prefix web ci && npm --prefix web run build"
        );
        source
            .push_str("const INDEX: Option<&str> = None;\nconst ASSETS: &[(&str, &[u8])] = &[];\n");
    }
    let output =
        Path::new(&env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR")).join("dashboard_assets.rs");
    fs::write(output, source).expect("write dashboard asset manifest");
}
