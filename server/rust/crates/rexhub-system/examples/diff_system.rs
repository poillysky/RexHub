use std::path::{Path, PathBuf};

use rexhub_core::{AppPaths, CoreState};

#[tokio::main]
async fn main() {
    let root = PathBuf::from(std::env::var("REXHUB_APP_ROOT").expect("REXHUB_APP_ROOT"));
    let meta_db = PathBuf::from(std::env::var("SNS_META_DB").expect("SNS_META_DB"));
    let rexhub_data_dir = PathBuf::from(std::env::var("REXHUB_DATA_DIR").expect("REXHUB_DATA_DIR"));
    let bind_addr = std::env::var("REXHUB_BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:0".into());
    let server_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("server dir")
        .to_path_buf();

    let data_dir = root.join("data");
    let paths = AppPaths {
        config_dir: server_dir.join("config"),
        maps_dir: server_dir.join("maps"),
        backups_dir: root.join("backups"),
        presets_dir: data_dir.join("presets"),
        extract_dir: data_dir.join("p115-extract"),
        root,
        data_dir,
        rexhub_data_dir,
        meta_db,
    };

    let state = CoreState::init_with_paths(paths)
        .await
        .expect("init CoreState");
    let app = rexhub_system::router(state);
    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .expect("bind listener");
    eprintln!(
        "diff_system listening on {}",
        listener.local_addr().unwrap()
    );
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .expect("serve");
}
