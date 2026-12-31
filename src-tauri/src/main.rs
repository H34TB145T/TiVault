#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    #[cfg(debug_assertions)]
    if run_maintenance() {
        return;
    }
    tivault_lib::run();
}

#[cfg(debug_assertions)]
fn run_maintenance() -> bool {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next();
    if matches!(
        mode.as_deref().and_then(|value| value.to_str()),
        Some("--clean-sync-duplicates" | "--drain-sync" | "--empty-recycle-bin")
    ) {
        let Some(data_dir) = args.next() else {
            std::process::exit(2);
        };
        let path = std::path::Path::new(&data_dir);
        let result = match mode.as_deref().and_then(|value| value.to_str()) {
            Some("--drain-sync") => tivault_lib::drain_sync(path),
            Some("--empty-recycle-bin") => {
                let counts: Vec<usize> = args
                    .filter_map(|value| value.to_str()?.parse().ok())
                    .collect();
                let [trash, keep] = counts.as_slice() else {
                    std::process::exit(2);
                };
                tivault_lib::empty_recycle_bin(path, *trash, *keep)
            }
            _ => tivault_lib::clean_sync_duplicates(path),
        };
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return true;
    }
    false
}
