use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CaptureTarget {
    pub output_name: String,
    pub rect: Rect,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone, Default)]
pub struct OutputInfo {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct PortalSelection {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub source_type: u32,
}

#[derive(Debug, Clone, Default)]
pub struct StreamInfo {
    pub id: u32,
    pub portal: Option<PortalSelection>,
}

#[derive(Debug, Default)]
pub struct Resolver {
    pub streams: HashMap<u32, StreamInfo>,
    pub outputs: HashMap<String, OutputInfo>,
    /// Portal selections that arrived before the matching PipeWire stream.
    pending_portal: HashMap<u32, PortalSelection>,
}

impl Resolver {
    pub fn add_stream(&mut self, mut info: StreamInfo) {
        if let Some(p) = self.pending_portal.remove(&info.id) {
            info.portal = Some(p);
        }
        self.streams.insert(info.id, info);
    }

    pub fn remove_stream(&mut self, id: u32) {
        self.streams.remove(&id);
        self.pending_portal.remove(&id);
    }

    pub fn set_portal(&mut self, node_id: u32, sel: PortalSelection) {
        if let Some(stream) = self.streams.get_mut(&node_id) {
            stream.portal = Some(sel);
        } else {
            self.pending_portal.insert(node_id, sel);
        }
    }

    pub fn add_output(&mut self, info: OutputInfo) {
        self.outputs.insert(info.name.clone(), info);
    }

    pub fn resolve(&self) -> Vec<CaptureTarget> {
        if self.outputs.is_empty() {
            return Vec::new();
        }

        let mut targets = Vec::new();
        let mut had_unmatched = false;

        for stream in self.streams.values() {
            let Some(portal) = &stream.portal else {
                continue;
            };
            if let Some(output) = self.match_portal(portal) {
                targets.push(CaptureTarget {
                    output_name: output.name.clone(),
                    rect: Rect { x: 0, y: 0, w: output.width, h: output.height },
                    label: format!("Output: {}", output.name),
                });
            } else {
                had_unmatched = true;
            }
        }

        if had_unmatched {
            // Portal confirmed a screencast but the rect didn't match any output's
            // bounds (likely a Window or Virtual source, or unusual scaling).
            // Draw on every output so the user still sees the warning.
            return self
                .outputs
                .values()
                .map(|o| self.full_output_target(o))
                .collect();
        }

        targets
    }

    fn match_portal(&self, portal: &PortalSelection) -> Option<&OutputInfo> {
        // source_type: 1 = Monitor, 2 = Window, 4 = Virtual (per xdg-desktop-portal).
        // For Monitor, the rect equals one output's logical bounds — exact match.
        // For Window/Virtual, the rect is a sub-region; needs different handling
        // (not implemented yet — falls through to all-outputs).
        if portal.source_type != 1 {
            return None;
        }
        self.outputs.values().find(|o| {
            o.x == portal.x
                && o.y == portal.y
                && o.width as i32 == portal.w
                && o.height as i32 == portal.h
        })
    }

    fn full_output_target(&self, o: &OutputInfo) -> CaptureTarget {
        CaptureTarget {
            output_name: o.name.clone(),
            rect: Rect { x: 0, y: 0, w: o.width, h: o.height },
            label: format!("Output: {}", o.name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(name: &str) -> OutputInfo {
        OutputInfo { name: name.into(), x: 0, y: 0, width: 1920, height: 1080 }
    }

    fn out_at(name: &str, x: i32, y: i32, w: u32, h: u32) -> OutputInfo {
        OutputInfo { name: name.into(), x, y, width: w, height: h }
    }

    fn stream(id: u32) -> StreamInfo {
        StreamInfo { id, portal: None }
    }

    #[test]
    fn no_streams_no_targets() {
        let mut r = Resolver::default();
        r.add_output(out("eDP-1"));
        assert!(r.resolve().is_empty());
    }

    #[test]
    fn stream_without_portal_is_ignored() {
        // PipeWire told us about a video source but the portal hasn't named it →
        // it's almost certainly a webcam, not a screencast.
        let mut r = Resolver::default();
        r.add_output(out("eDP-1"));
        r.add_output(out("DP-2"));
        r.add_stream(stream(7));
        assert!(r.resolve().is_empty());
    }

    #[test]
    fn portal_rect_matches_exact_output() {
        let mut r = Resolver::default();
        r.add_output(out_at("eDP-1", 0, 0, 1920, 1200));
        r.add_output(out_at("DP-1", 5760, 960, 2560, 1440));
        r.add_stream(stream(143));
        r.set_portal(
            143,
            PortalSelection { x: 5760, y: 960, w: 2560, h: 1440, source_type: 1 },
        );
        let t = r.resolve();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].output_name, "DP-1");
    }

    #[test]
    fn portal_arriving_before_stream_is_applied() {
        let mut r = Resolver::default();
        r.add_output(out_at("DP-1", 0, 0, 2560, 1440));
        r.set_portal(
            7,
            PortalSelection { x: 0, y: 0, w: 2560, h: 1440, source_type: 1 },
        );
        r.add_stream(stream(7));
        let t = r.resolve();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].output_name, "DP-1");
    }

    #[test]
    fn portal_rect_without_match_falls_back_to_all() {
        // Portal confirmed a screencast but its rect doesn't match any output —
        // likely a Window or Virtual source (not implemented yet).
        let mut r = Resolver::default();
        r.add_output(out_at("eDP-1", 0, 0, 1920, 1200));
        r.add_output(out_at("DP-1", 1920, 0, 2560, 1440));
        r.add_stream(stream(7));
        r.set_portal(
            7,
            PortalSelection { x: 100, y: 100, w: 800, h: 600, source_type: 2 },
        );
        assert_eq!(r.resolve().len(), 2);
    }

    #[test]
    fn remove_stream_clears_targets() {
        let mut r = Resolver::default();
        r.add_output(out_at("DP-1", 0, 0, 2560, 1440));
        r.add_stream(stream(7));
        r.set_portal(
            7,
            PortalSelection { x: 0, y: 0, w: 2560, h: 1440, source_type: 1 },
        );
        assert_eq!(r.resolve().len(), 1);
        r.remove_stream(7);
        assert!(r.resolve().is_empty());
    }
}
