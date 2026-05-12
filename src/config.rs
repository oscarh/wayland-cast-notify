use std::path::PathBuf;

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;

#[derive(Debug, Clone)]
pub struct Config {
    pub border: Border,
    pub message: Message,
}

#[derive(Debug, Clone, Copy)]
pub struct Border {
    pub color: Rgba,
    pub thickness: u32,
}

#[derive(Debug, Clone)]
pub struct Message {
    pub text: String,
    pub position: Position,
    pub font_size: u32,
    pub font_color: Rgba,
    pub background: Rgba,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub fn as_color(self) -> tiny_skia::Color {
        tiny_skia::Color::from_rgba8(self.r, self.g, self.b, self.a)
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            border: Border {
                color: Rgba { r: 0xFF, g: 0x00, b: 0x00, a: 0xFF },
                thickness: 4,
            },
            message: Message {
                text: String::new(),
                position: Position::Top,
                font_size: 18,
                font_color: Rgba { r: 0xFF, g: 0xFF, b: 0xFF, a: 0xFF },
                background: Rgba { r: 0xFF, g: 0x00, b: 0x00, a: 0xFF },
            },
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct RawConfig {
    border: Option<RawBorder>,
    message: Option<RawMessage>,
}

#[derive(Debug, Deserialize)]
struct RawBorder {
    color: Option<String>,
    thickness: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct RawMessage {
    text: Option<String>,
    position: Option<String>,
    font_size: Option<u32>,
    font_color: Option<String>,
    background: Option<String>,
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = config_path();
        Self::load_from(path.as_deref())
    }

    pub fn load_from(path: Option<&std::path::Path>) -> Result<Self> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        if !path.exists() {
            tracing::debug!(path = %path.display(), "no config file, using defaults");
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("reading {}", path.display()))?;
        let raw: RawConfig = toml::from_str(&raw)
            .with_context(|| format!("parsing {}", path.display()))?;
        Self::from_raw(raw)
    }

    fn from_raw(raw: RawConfig) -> Result<Self> {
        let mut cfg = Self::default();
        if let Some(b) = raw.border {
            if let Some(c) = b.color {
                cfg.border.color = parse_color(&c).context("[border] color")?;
            }
            if let Some(t) = b.thickness {
                cfg.border.thickness = t;
            }
        }
        if let Some(m) = raw.message {
            if let Some(t) = m.text {
                cfg.message.text = t;
            }
            if let Some(p) = m.position {
                cfg.message.position = parse_position(&p).context("[message] position")?;
            }
            if let Some(s) = m.font_size {
                cfg.message.font_size = s;
            }
            if let Some(c) = m.font_color {
                cfg.message.font_color = parse_color(&c).context("[message] font_color")?;
            }
            if let Some(c) = m.background {
                cfg.message.background = parse_color(&c).context("[message] background")?;
            }
        }
        Ok(cfg)
    }
}

fn config_path() -> Option<PathBuf> {
    directories::BaseDirs::new()
        .map(|d| d.config_dir().join("wayland-cast-notify.conf"))
}

fn parse_color(s: &str) -> Result<Rgba> {
    let s = s.trim().trim_start_matches('#');
    let (r, g, b, a) = match s.len() {
        6 => (
            u8::from_str_radix(&s[0..2], 16)?,
            u8::from_str_radix(&s[2..4], 16)?,
            u8::from_str_radix(&s[4..6], 16)?,
            0xFF,
        ),
        8 => (
            u8::from_str_radix(&s[0..2], 16)?,
            u8::from_str_radix(&s[2..4], 16)?,
            u8::from_str_radix(&s[4..6], 16)?,
            u8::from_str_radix(&s[6..8], 16)?,
        ),
        _ => bail!("expected #RRGGBB or #RRGGBBAA, got {:?}", s),
    };
    Ok(Rgba { r, g, b, a })
}

fn parse_position(s: &str) -> Result<Position> {
    match s {
        "top" => Ok(Position::Top),
        "bottom" => Ok(Position::Bottom),
        "top-left" => Ok(Position::TopLeft),
        "top-right" => Ok(Position::TopRight),
        "bottom-left" => Ok(Position::BottomLeft),
        "bottom-right" => Ok(Position::BottomRight),
        _ => Err(anyhow!(
            "expected one of top|bottom|top-left|top-right|bottom-left|bottom-right, got {:?}",
            s
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_documented() {
        let c = Config::default();
        assert_eq!(c.border.thickness, 4);
        assert_eq!(c.message.position, Position::Top);
        assert_eq!(c.message.font_size, 18);
    }

    #[test]
    fn full_config_overrides() {
        let raw: RawConfig = toml::from_str(
            r##"
                [border]
                color = "#00FF00"
                thickness = 10

                [message]
                text = "hello"
                position = "bottom-right"
                font_size = 30
                font_color = "#112233"
                background = "#44556677"
            "##,
        )
        .unwrap();
        let c = Config::from_raw(raw).unwrap();
        assert_eq!(c.border.color, Rgba { r: 0, g: 0xFF, b: 0, a: 0xFF });
        assert_eq!(c.border.thickness, 10);
        assert_eq!(c.message.text, "hello");
        assert_eq!(c.message.position, Position::BottomRight);
        assert_eq!(c.message.font_size, 30);
        assert_eq!(c.message.font_color, Rgba { r: 0x11, g: 0x22, b: 0x33, a: 0xFF });
        assert_eq!(
            c.message.background,
            Rgba { r: 0x44, g: 0x55, b: 0x66, a: 0x77 }
        );
    }

    #[test]
    fn empty_config_is_defaults() {
        let raw: RawConfig = toml::from_str("").unwrap();
        let c = Config::from_raw(raw).unwrap();
        let d = Config::default();
        assert_eq!(c.border.thickness, d.border.thickness);
        assert_eq!(c.message.text, d.message.text);
    }

    #[test]
    fn bad_position_errors() {
        let raw: RawConfig = toml::from_str(r#"[message]
position = "middle""#).unwrap();
        assert!(Config::from_raw(raw).is_err());
    }
}
