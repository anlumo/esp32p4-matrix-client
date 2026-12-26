fn main() {
    embuild::espidf::sysenv::output();
    // See src/tasks.rs.
    println!("cargo:rustc-link-arg=-Wl,--wrap=pthread_internal_local_storage_destructor_callback");
    // Lower limit for the clock: the board has no battery-backed one.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    println!("cargo:rustc-env=BUILD_UNIX_TIME={now}");
}
