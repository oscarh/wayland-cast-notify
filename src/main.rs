use std::collections::HashSet;

use anyhow::{Context, Result};
use calloop::EventLoop;
use calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_layer, delegate_output, delegate_registry, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        wlr_layer::{LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        WaylandSurface,
    },
    shm::{Shm, ShmHandler},
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_output::WlOutput, wl_region::WlRegion, wl_surface::WlSurface},
    Connection, Dispatch, QueueHandle,
};

mod capture;
mod config;
mod overlay;
mod pipewire;
mod portal;

use capture::{OutputInfo as CapOutputInfo, PortalSelection, Resolver};
use config::Config;
use overlay::{Overlay, TextRenderer};

struct App {
    registry_state: RegistryState,
    output_state: OutputState,
    compositor_state: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    qh: QueueHandle<App>,

    config: Config,
    resolver: Resolver,
    overlays: Vec<Overlay>,
    text: TextRenderer,
    exit: bool,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("wayland_cast_notify=info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let config = Config::load().context("loading config")?;
    tracing::info!(?config, "loaded config");

    let conn = Connection::connect_to_env().context("connecting to Wayland")?;
    let (globals, event_queue) =
        registry_queue_init::<App>(&conn).context("registry init")?;
    let qh: QueueHandle<App> = event_queue.handle();

    let mut app = App {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        compositor_state: CompositorState::bind(&globals, &qh)
            .context("wl_compositor not advertised")?,
        layer_shell: LayerShell::bind(&globals, &qh)
            .context("wlr-layer-shell not advertised (needs a wlroots-based compositor)")?,
        shm: Shm::bind(&globals, &qh).context("wl_shm not advertised")?,
        qh: qh.clone(),
        config,
        resolver: Resolver::default(),
        overlays: Vec::new(),
        text: TextRenderer::new(),
        exit: false,
    };

    let mut event_loop: EventLoop<App> = EventLoop::try_new().context("calloop")?;

    let (pw_tx, pw_rx) = calloop::channel::channel::<pipewire::Event>();
    let _pw_handle = pipewire::spawn(pw_tx).context("spawning pipewire thread")?;

    event_loop
        .handle()
        .insert_source(pw_rx, |event, _, app: &mut App| {
            if let calloop::channel::Event::Msg(msg) = event {
                app.handle_pw(msg);
            }
        })
        .map_err(|e| anyhow::anyhow!("inserting pipewire channel: {e}"))?;

    let (portal_tx, portal_rx) = calloop::channel::channel::<portal::Event>();
    let _portal_handle = match portal::spawn(portal_tx) {
        Ok(h) => Some(h),
        Err(e) => {
            tracing::warn!(error = ?e, "portal monitor unavailable; falling back to all-outputs draw");
            None
        }
    };

    event_loop
        .handle()
        .insert_source(portal_rx, |event, _, app: &mut App| {
            if let calloop::channel::Event::Msg(msg) = event {
                app.handle_portal(msg);
            }
        })
        .map_err(|e| anyhow::anyhow!("inserting portal channel: {e}"))?;

    WaylandSource::new(conn, event_queue)
        .insert(event_loop.handle())
        .map_err(|e| anyhow::anyhow!("inserting wayland source: {e}"))?;

    // Initial dispatch to receive output advertisements before we start drawing.
    event_loop.dispatch(None, &mut app)?;
    app.refresh_outputs();

    while !app.exit {
        event_loop.dispatch(None, &mut app)?;
    }

    Ok(())
}

impl App {
    fn handle_pw(&mut self, event: pipewire::Event) {
        match event {
            pipewire::Event::StreamAdded(info) => {
                tracing::debug!(id = info.id, "video stream observed");
                self.resolver.add_stream(info);
            }
            pipewire::Event::StreamRemoved(id) => {
                let was_screencast = self
                    .resolver
                    .streams
                    .get(&id)
                    .map(|s| s.portal.is_some())
                    .unwrap_or(false);
                self.resolver.remove_stream(id);
                if was_screencast {
                    tracing::info!(id, "screencast stream removed");
                }
            }
        }
        self.reconcile();
    }

    fn handle_portal(&mut self, event: portal::Event) {
        let sel = PortalSelection {
            x: event.x,
            y: event.y,
            w: event.w,
            h: event.h,
            source_type: event.source_type,
        };
        self.resolver.set_portal(event.node_id, sel);
        tracing::info!(
            node_id = event.node_id,
            x = event.x,
            y = event.y,
            w = event.w,
            h = event.h,
            source_type = event.source_type,
            "screencast confirmed by portal"
        );
        self.reconcile();
    }

    fn refresh_outputs(&mut self) {
        // Rebuild the resolver's view of outputs from SCTK's OutputState.
        self.resolver.outputs.clear();
        for output in self.output_state.outputs() {
            if let Some(info) = self.output_state.info(&output) {
                if let Some(name) = info.name {
                    let (w, h) = info.logical_size.map(|(w, h)| (w as u32, h as u32))
                        .unwrap_or_else(|| {
                            info.modes
                                .iter()
                                .find(|m| m.current)
                                .map(|m| (m.dimensions.0 as u32, m.dimensions.1 as u32))
                                .unwrap_or((0, 0))
                        });
                    let (x, y) = info.logical_position.unwrap_or((0, 0));
                    self.resolver
                        .add_output(CapOutputInfo { name, x, y, width: w, height: h });
                }
            }
        }
        self.reconcile();
    }

    fn reconcile(&mut self) {
        let targets = self.resolver.resolve();
        let want: HashSet<_> = targets.iter().cloned().collect();
        let have: HashSet<_> = self.overlays.iter().map(|o| o.target.clone()).collect();

        // Remove stale overlays.
        let before = self.overlays.len();
        self.overlays.retain(|o| want.contains(&o.target));
        if self.overlays.len() != before {
            tracing::debug!(removed = before - self.overlays.len(), "removed overlays");
        }

        // Add new overlays.
        for target in targets {
            if have.contains(&target) {
                continue;
            }
            let Some(output) = self.find_output(&target.output_name) else {
                tracing::warn!(name = %target.output_name, "no wl_output matches target");
                continue;
            };
            match Overlay::new(
                &self.qh,
                &self.compositor_state,
                &self.layer_shell,
                &self.shm,
                output,
                target.clone(),
            ) {
                Ok(o) => {
                    tracing::info!(output = %target.output_name, "overlay created");
                    self.overlays.push(o);
                }
                Err(e) => {
                    tracing::error!(error = ?e, "failed to create overlay");
                }
            }
        }
    }

    fn find_output(&self, name: &str) -> Option<WlOutput> {
        for output in self.output_state.outputs() {
            if let Some(info) = self.output_state.info(&output) {
                if info.name.as_deref() == Some(name) {
                    return Some(output);
                }
            }
        }
        None
    }

}

// ---- SCTK delegates ----

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &WlSurface,
        _new_factor: i32,
    ) {}

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &WlSurface,
        _new_transform: wayland_client::protocol::wl_output::Transform,
    ) {}

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &WlSurface,
        _time: u32,
    ) {}

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &WlSurface,
        _output: &WlOutput,
    ) {}

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &WlSurface,
        _output: &WlOutput,
    ) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _: &Connection, _qh: &QueueHandle<Self>, _output: WlOutput) {
        self.refresh_outputs();
    }

    fn update_output(&mut self, _: &Connection, _qh: &QueueHandle<Self>, _output: WlOutput) {
        self.refresh_outputs();
    }

    fn output_destroyed(&mut self, _: &Connection, _qh: &QueueHandle<Self>, _output: WlOutput) {
        self.refresh_outputs();
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _qh: &QueueHandle<Self>, layer: &LayerSurface) {
        self.overlays.retain(|o| o.layer.wl_surface() != layer.wl_surface());
    }

    fn configure(
        &mut self,
        _: &Connection,
        _qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        let surface = layer.wl_surface().clone();
        let (w, h) = configure.new_size;
        let App { overlays, config, text, .. } = self;
        for overlay in overlays.iter_mut() {
            if overlay.wl_surface() == &surface {
                let (w, h) = if w == 0 || h == 0 {
                    (overlay.target.rect.w, overlay.target.rect.h)
                } else {
                    (w, h)
                };
                overlay.on_configure(w, h);
                if let Err(e) = overlay.draw(config, text) {
                    tracing::error!(error = ?e, "draw failed on configure");
                }
            }
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState];
}

delegate_compositor!(App);
delegate_output!(App);
delegate_layer!(App);
delegate_shm!(App);
delegate_registry!(App);

// wl_region has no events but Dispatch must still be implemented for the
// surface-creation queue handle to be usable.
impl Dispatch<WlRegion, ()> for App {
    fn event(
        _state: &mut Self,
        _proxy: &WlRegion,
        _event: <WlRegion as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}
