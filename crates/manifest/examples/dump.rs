//! Debug helper: print `load(path)` as JSON (parity against orchconf.load); `--doc PATH` prints the
//! typed YAML tree instead (parity against yaml.safe_load).
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--doc") {
        match hd_manifest::load_doc(std::path::Path::new(&args[1])) {
            Ok(n) => println!("{}", n.repr()),
            Err(e) => println!("ERR {e}"),
        }
        return;
    }
    let p = args.first().map(std::path::PathBuf::from);
    match hd_manifest::load(p.as_deref()) {
        Ok(c) => println!("{}", serde_json::to_string(&c.raw).unwrap()),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1)
        }
    }
}
