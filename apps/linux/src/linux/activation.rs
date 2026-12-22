//! Route desktop launches through the host session bus, outside agent control sockets.
use std::time::Duration;
use zbus::Connection;

const PATH: &str = "/app/agentscreen/Desktop";
const INTERFACE: &str = "app.agentscreen.Desktop";
const TIMEOUT: Duration = Duration::from_secs(2);

fn bus_name() -> String {
    match agent_screen_mcp::endpoint::instance() {
        Some(instance) => format!("{INTERFACE}.instance_{instance}"),
        None => INTERFACE.to_owned(),
    }
}

struct Desktop(Box<dyn Fn() -> bool + Send + Sync>);

#[zbus::interface(name = "app.agentscreen.Desktop")]
impl Desktop {
    fn present(&self) -> bool {
        (self.0)()
    }
}

pub(crate) async fn serve(
    present: impl Fn() -> bool + Send + Sync + 'static,
) -> anyhow::Result<Connection> {
    let builder = zbus::connection::Builder::session()?
        .name(bus_name())?
        .serve_at(PATH, Desktop(Box::new(present)))?;
    Ok(tokio::time::timeout(TIMEOUT, builder.build()).await??)
}

pub(crate) async fn present() -> bool {
    let request = async {
        let conn = Connection::session().await?;
        conn.call_method(Some(bus_name()), PATH, Some(INTERFACE), "Present", &())
            .await?
            .body()
            .deserialize::<bool>()
    };
    matches!(tokio::time::timeout(TIMEOUT, request).await, Ok(Ok(true)))
}
