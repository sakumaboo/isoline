//! The project manifest, `isoline.toml` (docs/DESIGN.md §13.1).
//!
//! ```toml
//! [project]
//! name    = "my-game-materials"
//! out_dir = "assets/textures/generated"
//!
//! [defaults]
//! size    = 1024
//! backend = "cpu"
//! format  = "png"
//!
//! [[target]]
//! graph  = "materials/bricks.isoline"
//! size   = 2048
//! params = { rows = 10, gap = 0.02 }
//!
//!   [target.outputs.albedo]
//!   file = "bricks_BaseColor.png"
//! ```
//!
//! Relative paths are resolved against the manifest's directory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::encode::{Error, Format, validate_bits};

pub const MANIFEST_NAME: &str = "isoline.toml";

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub name: Option<String>,
    pub out_dir: Option<String>,
}

/// `size = 1024`, `size = "1024x512"` or `size = [1024, 512]`.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Size {
    Square(u32),
    Pair([u32; 2]),
    Text(#[serde(deserialize_with = "de_size_text")] (u32, u32)),
}

fn de_size_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<(u32, u32), D::Error> {
    let s = String::deserialize(d)?;
    parse_size(&s).map_err(serde::de::Error::custom)
}

/// Parse `N` or `WxH` (1..=16384 per axis).
pub fn parse_size(s: &str) -> Result<(u32, u32), String> {
    let parse = |t: &str| {
        t.trim()
            .parse::<u32>()
            .ok()
            .filter(|&n| (1..=16384).contains(&n))
            .ok_or_else(|| format!("invalid size `{t}` (expected 1..=16384)"))
    };
    match s.split_once(['x', 'X', '×']) {
        Some((w, h)) => Ok((parse(w)?, parse(h)?)),
        None => {
            let n = parse(s)?;
            Ok((n, n))
        }
    }
}

impl Size {
    pub fn get(self) -> (u32, u32) {
        match self {
            Size::Square(n) => (n, n),
            Size::Pair([w, h]) => (w, h),
            Size::Text(p) => p,
        }
    }
}

/// A param value: number or boolean.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum ParamValue {
    Bool(bool),
    Int(i64),
    Float(f64),
}

impl ParamValue {
    pub fn as_f64(self) -> f64 {
        match self {
            ParamValue::Bool(b) => f64::from(u8::from(b)),
            ParamValue::Int(i) => i as f64,
            ParamValue::Float(f) => f,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Defaults {
    pub size: Option<Size>,
    pub backend: Option<String>,
    pub format: Option<String>,
    pub bits: Option<u8>,
    pub seed: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputSettings {
    pub format: Option<String>,
    pub bits: Option<u8>,
    /// File name (relative to the output directory).
    pub file: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub graph: String,
    pub size: Option<Size>,
    pub backend: Option<String>,
    pub format: Option<String>,
    pub bits: Option<u8>,
    pub out_dir: Option<String>,
    #[serde(default)]
    pub params: BTreeMap<String, ParamValue>,
    /// Bake only these outputs.
    #[serde(default)]
    pub only: Vec<String>,
    #[serde(default)]
    pub outputs: BTreeMap<String, OutputSettings>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    #[serde(default)]
    pub project: Project,
    #[serde(default)]
    pub defaults: Defaults,
    #[serde(default, rename = "target")]
    pub targets: Vec<Target>,
    /// Directory containing the manifest (not part of the file).
    #[serde(skip)]
    pub dir: PathBuf,
}

impl Manifest {
    pub fn parse(text: &str, dir: &Path) -> Result<Manifest, Error> {
        let mut m: Manifest = toml::from_str(text).map_err(|e| Error(e.to_string()))?;
        m.dir = dir.to_path_buf();
        m.validate()?;
        Ok(m)
    }

    pub fn load(path: &Path) -> Result<Manifest, Error> {
        let text =
            std::fs::read_to_string(path).map_err(|e| Error(format!("{}: {e}", path.display())))?;
        let dir = path.parent().unwrap_or(Path::new("."));
        Manifest::parse(&text, dir).map_err(|e| Error(format!("{}: {e}", path.display())))
    }

    fn validate(&self) -> Result<(), Error> {
        let check_format =
            |f: &Option<String>, bits: Option<u8>, what: &str| -> Result<(), Error> {
                if let Some(f) = f {
                    let fmt = Format::from_name(f)
                        .ok_or_else(|| Error(format!("{what}: unknown format `{f}`")))?;
                    if let Some(b) = bits {
                        validate_bits(fmt, b).map_err(|e| Error(format!("{what}: {e}")))?;
                    }
                }
                Ok(())
            };
        let check_backend = |b: &Option<String>, what: &str| -> Result<(), Error> {
            match b.as_deref() {
                None | Some("auto" | "cpu" | "gpu") => Ok(()),
                Some(other) => Err(Error(format!(
                    "{what}: unknown backend `{other}` (auto, cpu or gpu)"
                ))),
            }
        };
        check_format(&self.defaults.format, self.defaults.bits, "[defaults]")?;
        check_backend(&self.defaults.backend, "[defaults]")?;
        for t in &self.targets {
            let what = format!("target `{}`", t.graph);
            check_format(&t.format, t.bits, &what)?;
            check_backend(&t.backend, &what)?;
            for (name, o) in &t.outputs {
                check_format(&o.format, o.bits, &format!("{what}, output `{name}`"))?;
            }
        }
        Ok(())
    }

    /// Absolute-or-relative path of a target's graph, resolved against the manifest.
    pub fn graph_path(&self, t: &Target) -> PathBuf {
        self.dir.join(&t.graph)
    }

    /// Output directory for a target (target > project > `out`).
    pub fn out_dir(&self, t: Option<&Target>) -> PathBuf {
        let d = t
            .and_then(|t| t.out_dir.as_deref())
            .or(self.project.out_dir.as_deref())
            .unwrap_or("out");
        self.dir.join(d)
    }
}

/// Search `start` and its ancestors for `isoline.toml`.
pub fn find_manifest(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(d) = dir {
        let p = d.join(MANIFEST_NAME);
        if p.is_file() {
            return Some(p);
        }
        dir = d.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESIGN_EXAMPLE: &str = r#"
[project]
name    = "my-game-materials"
out_dir = "assets/textures/generated"

[defaults]
size    = 1024
backend = "cpu"
format  = "png"

[[target]]
graph = "materials/bricks.isoline"
size  = 2048
params = { rows = 10, gap = 0.02 }

  [target.outputs.height]
  format = "exr"
  bits   = 16

  [target.outputs.albedo]
  file   = "bricks_BaseColor.png"
"#;

    #[test]
    fn parses_the_design_example() {
        let m = Manifest::parse(DESIGN_EXAMPLE, Path::new("proj")).unwrap();
        assert_eq!(m.defaults.size.unwrap().get(), (1024, 1024));
        let t = &m.targets[0];
        assert_eq!(t.size.unwrap().get(), (2048, 2048));
        assert_eq!(t.params["rows"].as_f64(), 10.0);
        assert_eq!(t.outputs["height"].bits, Some(16));
        assert_eq!(
            m.graph_path(t),
            Path::new("proj").join("materials/bricks.isoline")
        );
        assert_eq!(
            m.out_dir(Some(t)),
            Path::new("proj").join("assets/textures/generated")
        );
    }

    #[test]
    fn sizes() {
        let m = Manifest::parse("[defaults]\nsize = \"512x256\"", Path::new(".")).unwrap();
        assert_eq!(m.defaults.size.unwrap().get(), (512, 256));
        let m = Manifest::parse("[defaults]\nsize = [64, 32]", Path::new(".")).unwrap();
        assert_eq!(m.defaults.size.unwrap().get(), (64, 32));
    }

    #[test]
    fn rejects_mistakes() {
        assert!(Manifest::parse("[defaults]\nsise = 5", Path::new(".")).is_err());
        assert!(Manifest::parse("[defaults]\nformat = \"tga\"", Path::new(".")).is_err());
        assert!(
            Manifest::parse("[defaults]\nformat = \"png\"\nbits = 32", Path::new(".")).is_err()
        );
        assert!(
            Manifest::parse(
                "[[target]]\ngraph = \"a\"\nbackend = \"vulkan\"",
                Path::new(".")
            )
            .is_err()
        );
    }
}
