fn main() {
    println!("cargo:rerun-if-changed=goofycam.rc");
    println!("cargo:rerun-if-changed=assets/goofycam.ico");

    #[cfg(target_os = "windows")]
    {
        let rc = std::path::Path::new("goofycam.rc");
        let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
        let res = std::path::Path::new(&out_dir).join("goofycam.res");
        let rc_exe = r"C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\rc.exe";

        let status = std::process::Command::new(rc_exe)
            .arg("/nologo")
            .arg("/fo")
            .arg(&res)
            .arg(rc)
            .status()
            .expect("failed to run rc.exe");
        assert!(status.success(), "rc.exe failed");
        println!("cargo:rustc-link-arg={}", res.display());
    }
}
