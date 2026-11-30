//! `cargo run -p hd-extras --example check_plugin -- <herdr-plugin.toml>`
fn main() {
    let p = std::env::args().nth(1).expect("path");
    match hd_extras::check_plugin_toml(std::path::Path::new(&p)) {
        Ok(()) => println!("ok {p}"),
        Err(e) => {
            eprintln!("invalid: {e}");
            std::process::exit(1);
        }
    }
}
