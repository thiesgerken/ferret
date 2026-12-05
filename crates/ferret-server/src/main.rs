use std::{env, future::IntoFuture, net::SocketAddr, path::Path, sync::Arc};

use ferret_server::{
    AppState, ConfigKey, SessionKey, StartupError, WorkerSecret, config::Config, embeddings,
};
use sqlx::PgPool;
use tokio::{net::TcpListener, signal, sync::watch};
use tracing_subscriber::{EnvFilter, filter::LevelFilter};

/// The container ports. A dev stack overrides both, so several stacks run on one host.
const PUBLIC_ADDR: &str = "0.0.0.0:8080";
/// The plugin workers' API. Not exposed by the Ingress, a NetworkPolicy limits it to the workers.
const INTERNAL_ADDR: &str = "0.0.0.0:8081";

#[tokio::main]
async fn main() -> Result<(), StartupError> {
    match env::args().nth(1).as_deref() {
        None => serve().await,
        Some("schema") => {
            print!("{}", ferret_server::graphql::sdl());
            Ok(())
        }
        Some(command) => {
            Err(format!("unknown command {command:?}, run without one or with `schema`").into())
        }
    }
}

async fn serve() -> Result<(), StartupError> {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            EnvFilter::builder()
                .with_default_directive(LevelFilter::INFO.into())
                .from_env_lossy(),
        )
        .init();

    let database_url = required_env("FERRET_DATABASE_URL")?;
    let session_key = SessionKey::new(&required_env("FERRET_SESSION_SECRET")?)?;
    let config = Config::load(Path::new(&required_env("FERRET_CONFIG_FILE")?))?;
    let worker_secret = WorkerSecret::new(required_env("FERRET_WORKER_SECRET")?)?;
    let config_key = ConfigKey::new(&required_env("FERRET_CONFIG_KEY")?)?;
    // Only needed while no enabled admin exists, so its absence is judged by the bootstrap.
    let bootstrap_password = env::var("FERRET_BOOTSTRAP_PASSWORD").ok();

    // Non-search joins legitimately use Postgres plans; keep unrelated database warnings visible.
    let database_options = database_url
        .parse::<sqlx::postgres::PgConnectOptions>()?
        .options([("paradedb.planner_warnings", "off")]);
    let pool = PgPool::connect_with(database_options).await?;
    ferret_server::migrate(&pool).await?;
    ferret_server::bootstrap_admin(&pool, bootstrap_password.as_deref()).await?;
    let embedding = Arc::new(embeddings::prepare(&pool, config.embedding).await?);
    tokio::spawn(embeddings::run_pump(pool.clone(), embedding.clone()));

    let state = AppState::new(pool, session_key, worker_secret, embedding, config_key);
    let public_addr = listen_addr("FERRET_LISTEN_ADDR", PUBLIC_ADDR)?;
    let internal_addr = listen_addr("FERRET_INTERNAL_LISTEN_ADDR", INTERNAL_ADDR)?;
    let public = TcpListener::bind(public_addr).await?;
    let internal = TcpListener::bind(internal_addr).await?;
    tracing::info!(%public_addr, %internal_addr, "listening");

    let wakeups = tokio::spawn(ferret_server::listen_for_due_runs(state.clone()));
    let (stop, stopped) = watch::channel(false);
    tokio::spawn(async move {
        shutdown_requested().await;
        stop.send_replace(true);
    });
    let until_stopped = || {
        let mut stopped = stopped.clone();
        async move {
            let _ = stopped.wait_for(|stopped| *stopped).await;
        }
    };
    tokio::try_join!(
        axum::serve(public, ferret_server::router(state.clone()))
            .with_graceful_shutdown(until_stopped())
            .into_future(),
        axum::serve(internal, ferret_server::internal_router(state.clone()))
            .with_graceful_shutdown(until_stopped())
            .into_future(),
    )?;
    wakeups.abort();
    state.close_readiness().await;
    Ok(())
}

fn required_env(name: &str) -> Result<String, String> {
    env::var(name).map_err(|_| format!("{name} is not set"))
}

fn listen_addr(name: &str, default: &str) -> Result<SocketAddr, String> {
    let value = env::var(name).unwrap_or_else(|_| default.to_owned());
    value
        .parse()
        .map_err(|error| format!("{name} {value:?} is not a socket address: {error}"))
}

/// Ctrl-C locally, SIGTERM from Docker and Kubernetes.
async fn shutdown_requested() {
    let mut terminate = signal::unix::signal(signal::unix::SignalKind::terminate())
        .expect("SIGTERM handler can be installed");
    tokio::select! {
        _ = signal::ctrl_c() => {},
        _ = terminate.recv() => {},
    }
}
