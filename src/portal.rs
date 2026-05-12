use std::collections::HashMap;
use std::thread::JoinHandle;

use anyhow::{Context, Result};
use futures_util::stream::StreamExt;
use tokio::sync::oneshot;
use zbus::{
    fdo::MonitoringProxy, message::Type as MessageType, zvariant::OwnedValue, Connection,
    MatchRule,
};

#[derive(Debug, Clone, Copy)]
pub struct Event {
    pub node_id: u32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub source_type: u32,
}

pub struct Handle {
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn spawn(events_tx: calloop::channel::Sender<Event>) -> Result<Handle> {
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("wayland-cast-notify-portal".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    tracing::error!(error = ?e, "tokio runtime build failed");
                    return;
                }
            };
            if let Err(e) = rt.block_on(run(events_tx, shutdown_rx)) {
                tracing::error!(error = ?e, "portal thread terminated");
            }
        })
        .context("spawning portal thread")?;
    Ok(Handle { shutdown: Some(shutdown_tx), thread: Some(thread) })
}

async fn run(
    events_tx: calloop::channel::Sender<Event>,
    shutdown_rx: oneshot::Receiver<()>,
) -> Result<()> {
    let conn = Connection::session().await.context("connect session bus")?;
    let monitor = MonitoringProxy::new(&conn).await.context("Monitoring proxy")?;
    let rule: MatchRule = "type='signal',interface='org.freedesktop.portal.Request',member='Response'"
        .try_into()
        .context("MatchRule parse")?;
    monitor
        .become_monitor(&[rule], 0)
        .await
        .context("BecomeMonitor")?;
    tracing::info!("portal monitor active");

    let mut stream = zbus::MessageStream::from(&conn);

    tokio::select! {
        _ = shutdown_rx => {
            tracing::debug!("portal thread shutdown");
        }
        _ = async {
            while let Some(msg) = stream.next().await {
                match msg {
                    Ok(m) => process_message(&m, &events_tx),
                    Err(e) => tracing::debug!(error = ?e, "portal stream error"),
                }
            }
        } => {}
    }

    Ok(())
}

fn process_message(msg: &zbus::Message, events_tx: &calloop::channel::Sender<Event>) {
    let hdr = msg.header();
    if hdr.message_type() != MessageType::Signal {
        return;
    }
    if hdr.interface().map(|i| i.as_str()) != Some("org.freedesktop.portal.Request") {
        return;
    }
    if hdr.member().map(|m| m.as_str()) != Some("Response") {
        return;
    }

    let body = msg.body();
    let (code, results): (u32, HashMap<String, OwnedValue>) = match body.deserialize() {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!(error = ?e, "Response body deserialize failed");
            return;
        }
    };
    if code != 0 {
        return;
    }

    let Some(streams_val) = results.get("streams") else {
        return; // CreateSession / SelectSources responses have no streams
    };

    let streams: Vec<(u32, HashMap<String, OwnedValue>)> = match streams_val
        .try_clone()
        .ok()
        .and_then(|v| v.try_into().ok())
    {
        Some(s) => s,
        None => {
            tracing::warn!("Response streams field did not match expected a(ua{{sv}})");
            return;
        }
    };

    for (node_id, props) in streams {
        let position: Option<(i32, i32)> =
            props.get("position").and_then(|v| v.try_clone().ok()).and_then(|v| v.try_into().ok());
        let size: Option<(i32, i32)> =
            props.get("size").and_then(|v| v.try_clone().ok()).and_then(|v| v.try_into().ok());
        let source_type: u32 = props
            .get("source_type")
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| v.try_into().ok())
            .unwrap_or(0);

        let Some((x, y)) = position else {
            tracing::debug!(node_id, "stream missing position");
            continue;
        };
        let Some((w, h)) = size else {
            tracing::debug!(node_id, "stream missing size");
            continue;
        };

        tracing::info!(node_id, x, y, w, h, source_type, "portal stream selected");
        let _ = events_tx.send(Event { node_id, x, y, w, h, source_type });
    }
}
