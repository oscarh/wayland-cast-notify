use std::thread::JoinHandle;

use anyhow::Result;
use pipewire as pw;

use crate::capture::StreamInfo;

#[derive(Debug)]
pub enum Event {
    StreamAdded(StreamInfo),
    StreamRemoved(u32),
}

pub struct Handle {
    sender: pw::channel::Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

enum Command {
    Quit,
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = self.sender.send(Command::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn spawn(events_tx: calloop::channel::Sender<Event>) -> Result<Handle> {
    let (cmd_tx, cmd_rx) = pw::channel::channel();
    let thread = std::thread::Builder::new()
        .name("wayland-cast-notify-pw".into())
        .spawn(move || {
            if let Err(e) = run(events_tx, cmd_rx) {
                tracing::error!(error = ?e, "pipewire thread terminated");
            }
        })?;
    Ok(Handle { sender: cmd_tx, thread: Some(thread) })
}

fn run(
    events_tx: calloop::channel::Sender<Event>,
    cmd_rx: pw::channel::Receiver<Command>,
) -> Result<()> {
    pw::init();

    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let registry = core.get_registry_rc()?;

    let _quit_handle = {
        let ml_for_closure = mainloop.clone();
        cmd_rx.attach(mainloop.loop_(), move |cmd| match cmd {
            Command::Quit => ml_for_closure.quit(),
        })
    };

    let tx_add = events_tx.clone();
    let tx_remove = events_tx;
    let _listener = registry
        .add_listener_local()
        .global(move |global| {
            if let Some(info) = classify(global) {
                let _ = tx_add.send(Event::StreamAdded(info));
            }
        })
        .global_remove(move |id| {
            let _ = tx_remove.send(Event::StreamRemoved(id));
        })
        .register();

    mainloop.run();
    Ok(())
}

fn classify(global: &pw::registry::GlobalObject<&pw::spa::utils::dict::DictRef>) -> Option<StreamInfo> {
    if global.type_ != pw::types::ObjectType::Node {
        return None;
    }
    let props = global.props.as_ref()?;

    // Only filter is "is this a video stream?" — we can't identify a portal
    // backend by hard-coded names (xdg-desktop-portal-wlr / -kde / -gnome /
    // -hyprland all differ) and we no longer need to. The Resolver only acts
    // on streams whose node_id has been confirmed by the DBus portal monitor,
    // so non-screencast video nodes (webcams, virtual cams) are stored but
    // never turn into overlays. The portal-spec correlation is the source of
    // truth.
    let media_class = props.get("media.class").unwrap_or("");
    if !media_class.contains("Video") {
        return None;
    }

    Some(StreamInfo { id: global.id, portal: None })
}
