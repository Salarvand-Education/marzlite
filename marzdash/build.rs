// include_dir does not watch the folder, so tell cargo to.
fn main() {
    println!("cargo:rerun-if-changed=assets");
}
