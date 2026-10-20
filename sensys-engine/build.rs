use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=../sensys-formal/SenSysFormal/FFI.lean");
    println!("cargo:rerun-if-changed=../sensys-formal/SenSysFormal/Runtime.lean");
    println!("cargo:rerun-if-changed=../sensys-formal/SenSysFormal/Stateful.lean");
    println!("cargo:rerun-if-changed=native/sensys_kernel_shim.c");

    if env::var_os("CARGO_FEATURE_LEAN_KERNEL").is_none() {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let formal_dir = manifest_dir.join("../sensys-formal");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let obj_dir = out_dir.join("sensys-lean-objects");
    std::fs::create_dir_all(&obj_dir).unwrap();

    run(Command::new("lake")
        .arg("build")
        .arg("SenSysFormal.FFI")
        .current_dir(&formal_dir));

    // Resolve Lean from the formal package so elan honors its lean-toolchain pin.
    let lean_libdir = command_output(
        Command::new("lean")
            .arg("--print-libdir")
            .current_dir(&formal_dir),
    );
    let lean_libdir = PathBuf::from(lean_libdir.trim());
    let lean_root = lean_libdir
        .parent()
        .and_then(Path::parent)
        .expect("Lean libdir should be under <toolchain>/lib/lean")
        .to_path_buf();
    let lean_include = lean_root.join("include");

    let sources = [
        formal_dir.join(".lake/build/ir/SenSysFormal/Basic.c"),
        formal_dir.join(".lake/build/ir/SenSysFormal/Ir.c"),
        formal_dir.join(".lake/build/ir/SenSysFormal/Runtime.c"),
        formal_dir.join(".lake/build/ir/SenSysFormal/Stateful.c"),
        formal_dir.join(".lake/build/ir/SenSysFormal/FFI.c"),
        manifest_dir.join("native/sensys_kernel_shim.c"),
    ];

    let mut objects = Vec::new();
    for (index, source) in sources.iter().enumerate() {
        let object = obj_dir.join(format!("sensys_lean_{index}.o"));
        compile_c(&source, &object, &lean_include);
        objects.push(object);
    }

    let archive = out_dir.join("libsensys_lean_kernel.a");
    let mut ar = Command::new("ar");
    ar.arg("crus").arg(&archive);
    for object in &objects {
        ar.arg(object);
    }
    run(&mut ar);

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=sensys_lean_kernel");
    println!("cargo:rustc-link-search=native={}", lean_libdir.display());
    println!("cargo:rustc-link-lib=dylib=leanshared");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lean_libdir.display());
}

fn compile_c(source: &Path, object: &Path, include: &Path) {
    run(Command::new("cc")
        .arg("-std=c11")
        .arg("-O2")
        .arg("-I")
        .arg(include)
        .arg("-c")
        .arg(source)
        .arg("-o")
        .arg(object));
}

fn command_output(command: &mut Command) -> String {
    let output = command.output().expect("failed to run command");
    if !output.status.success() {
        panic!(
            "command failed: {:?}\nstdout:\n{}\nstderr:\n{}",
            command,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8(output.stdout).expect("command output should be utf-8")
}

fn run(command: &mut Command) {
    let status = command.status().expect("failed to run command");
    if !status.success() {
        panic!("command failed: {command:?}");
    }
}
