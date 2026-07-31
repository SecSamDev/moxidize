fn main() {
    println!("cargo:rerun-if-env-changed=MOXIDIZE_ENROLL_TOKEN");
    println!("cargo:rerun-if-env-changed=SERVER_ADDRESS");
    println!("cargo:rerun-if-env-changed=SERVER_PORT");
    println!("cargo:rerun-if-env-changed=CA_CERT");
}
