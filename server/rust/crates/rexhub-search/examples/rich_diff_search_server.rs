use std::path::PathBuf;

use rexhub_core::{AppPaths, CoreState};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::var("REXHUB_APP_ROOT")
        .map(PathBuf::from)
        .unwrap_or(std::env::current_dir()?);
    let meta_db = PathBuf::from(std::env::var("SNS_META_DB")?);
    let bind = std::env::var("REXHUB_BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:0".to_string());

    let mut paths = AppPaths::for_root(root.clone(), root.join("data"), meta_db);
    let server_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let server_dir = std::fs::canonicalize(&server_dir).unwrap_or(server_dir);
    paths.maps_dir = server_dir.join("maps");
    paths.config_dir = server_dir.join("config");
    let data_dir = paths.data_dir.clone();
    let rexhub_data_dir = paths.rexhub_data_dir.clone();
    std::fs::create_dir_all(&data_dir)?;
    std::fs::create_dir_all(&rexhub_data_dir)?;

    let state = CoreState::init_with_paths(paths).await?;
    let app = axum::Router::new()
        .route("/health", axum::routing::get(|| async { "ok" }))
        .merge(rexhub_search::router(state));

    let listener = tokio::net::TcpListener::bind(&bind).await?;
    println!("BOUND {}", listener.local_addr()?);
    use std::io::Write;
    let _ = std::io::stdout().flush();
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}
