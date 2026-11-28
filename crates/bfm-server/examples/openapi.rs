fn main() {
    let spec = bfm_server::openapi::render().unwrap_or_else(|e| panic!("{e}"));
    print!("{spec}");
}
