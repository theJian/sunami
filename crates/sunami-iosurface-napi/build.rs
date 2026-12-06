fn main() {
    println!("cargo:rustc-link-lib=framework=IOSurface");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-undefined,dynamic_lookup");
}
