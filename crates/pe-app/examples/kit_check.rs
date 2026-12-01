//! A kit's script build, measured: the build identity B and the tower game's module, built with the kit's own toolchain
//! and pe-sdk (scripts/friend-kit/kit_toolchain.py), as pe-app finds them beside its executable. Two kits of one commit,
//! a Windows one and a Linux one, must print the same two lines, or their players can't share a scripted world: the
//! session refuses a member whose B differs, and a module that differs fails its attestation.
//! `cargo run -p pe-app --release --example kit_check -- <kit folder> <empty work folder>`.

use std::path::PathBuf;

use pe_logic::build::{Toolchain, build_archive, build_identity};

fn main() {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [kit, work] = args.as_slice() else {
        eprintln!("usage: kit_check <kit folder> <empty work folder>");
        std::process::exit(2);
    };
    let tc = Toolchain::in_bin(&kit.join("toolchain").join("bin")).unwrap_or_else(|e| fail(&e.to_string()));
    let sdk = kit.join("pe-sdk");
    let b = build_identity(&tc, &sdk).unwrap_or_else(|e| fail(&e.to_string()));
    println!("kit_check: B {}", hex(&b.0));
    std::fs::create_dir_all(work).unwrap_or_else(|e| fail(&e.to_string()));
    // The build's thread stack, as the build service runs it (pe-logic's settings).
    let stack = pe_logic::Settings::default().thread_stack();
    let (tc, sdk, work) = (tc.clone(), sdk.clone(), work.clone());
    let wasm = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            build_archive(&tc, &pe_app::tower::archive(), &sdk, &work.join("src"), &work.join("target"), true)
        })
        .expect("a build thread")
        .join()
        .expect("the build thread")
        .unwrap_or_else(|e| fail(&e.to_string()));
    let h = pe_seams::Hash::of("pe.logic.module", &wasm);
    println!("kit_check: tower module {} ({} bytes)", hex(&h.0), wasm.len());
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn fail(e: &str) -> ! {
    eprintln!("kit_check: {e}");
    std::process::exit(1)
}
