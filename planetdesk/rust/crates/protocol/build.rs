fn main() {
    let protoc = protoc_bin_vendored::protoc_bin_path().expect("vendored protoc");
    std::env::set_var("PROTOC", protoc);
    println!("cargo:rerun-if-changed=proto/planetdesk.proto");
    prost_build::Config::new()
        .compile_protos(&["proto/planetdesk.proto"], &["proto"])
        .expect("compile planetdesk.proto");
}
