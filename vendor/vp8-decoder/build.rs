//! Not part of the published crate: the kernels for the vector unit of the ESP32-P4. The
//! compiler of ESP-IDF knows its instructions, LLVM does not. It is in the PATH after
//! ESP-IDF's export.sh.

use std::env::var;

fn main() {
    println!("cargo:rerun-if-changed=src/pie.S");
    println!("cargo:rerun-if-env-changed=MCU");
    let espidf = var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "espidf");
    if espidf && var("MCU").is_ok_and(|chip| chip == "esp32p4") {
        println!("cargo:rustc-cfg=vp8_pie");
        cc::Build::new()
            .compiler("riscv32-esp-elf-gcc")
            .archiver("riscv32-esp-elf-ar")
            .no_default_flags(true)
            .file("src/pie.S")
            .flag("-march=rv32imafc_zicsr_zifencei_xespv")
            .flag("-mabi=ilp32f")
            .compile("vp8_pie");
    }
}
