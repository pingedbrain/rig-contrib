//! Loopback test servers. Always bind port 0 so tests never collide.

use std::net::SocketAddr;

use tokio::task::JoinHandle;

/// Binds a free loopback port. Call this first when the router needs the
/// server's own URL, then pass the listener to [`serve_listener`].
pub async fn bind_loopback() -> anyhow::Result<tokio::net::TcpListener> {
    Ok(tokio::net::TcpListener::bind("127.0.0.1:0").await?)
}

/// Serves `router` on an already bound `listener`. Abort the handle to stop it.
pub fn serve_listener(listener: tokio::net::TcpListener, router: axum::Router) -> JoinHandle<()> {
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    })
}

/// Binds a free loopback port and serves `router` on it. Returns the bound
/// address and the server task.
pub async fn serve(router: axum::Router) -> anyhow::Result<(SocketAddr, JoinHandle<()>)> {
    let listener = bind_loopback().await?;
    let addr = listener.local_addr()?;
    Ok((addr, serve_listener(listener, router)))
}

/// Binds a free loopback port, builds the router from the server's own base
/// URL (`http://127.0.0.1:port`), serves it, and returns that base URL. For
/// servers that must know their URL before they are built.
pub async fn serve_with_url(build: impl FnOnce(&str) -> axum::Router) -> anyhow::Result<String> {
    let listener = bind_loopback().await?;
    let url = format!("http://{}", listener.local_addr()?);
    serve_listener(listener, build(&url));
    Ok(url)
}
