//! A Wavefront `.mtl` reader: the materials an `.obj` names, as the built-in shader has them (colour, glow, roughness,
//! metalness, opacity and their pictures).
//!
//! - **Read:** `newmtl`, `Kd`, `Ke`, `d`, `Tr`, `Ns`, and the widespread extensions `Pr` (roughness), `Pm` (metalness),
//!   `map_Kd`, `map_Ke`, `map_d`, `map_Pr`, `map_Pm`, `norm`, and `map_Bump`, `map_bump` or `bump`, which exporters fill
//!   with a normal map. A picture's options (`-s 1 1 1`, `-bm 0.5`) are skipped.
//! - **Shininess** (`Ns`) becomes roughness the way Blender writes it: `Ns = (30 * (1 - roughness))^2`.
//! - **Never refused:** a line that is wrong is skipped, and the material keeps its default there. A file past
//!   [`MAX_BYTES`] or [`MAX_MATERIALS`] is read up to that.
//!
//! The pictures' names are the file's own words. Whoever opens one decides whether it may.

use std::collections::HashMap;

/// The most of a file that is read [I].
pub const MAX_BYTES: usize = 4 << 20;
/// The most materials kept [I].
pub const MAX_MATERIALS: usize = 4096;

/// Pictures by what they are for, each a path as the file writes it, with `/` between folders; empty for none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Maps {
    pub color: String,
    pub emissive: String,
    pub opacity: String,
    pub roughness: String,
    pub metalness: String,
    pub normal: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    /// Linear, 0 to 1. Multiplies its picture.
    pub color: [f32; 3],
    /// Linear, 0 or more.
    pub emissive: [f32; 3],
    /// 1 is solid.
    pub opacity: f32,
    pub roughness: f32,
    pub metalness: f32,
    pub maps: Maps,
}

impl Default for Material {
    fn default() -> Self {
        Material {
            color: [0.8; 3],
            emissive: [0.0; 3],
            opacity: 1.0,
            roughness: 0.5,
            metalness: 0.0,
            maps: Maps::default(),
        }
    }
}

/// How many words follow a picture's option; `None` when it isn't one.
fn option_words(word: &str) -> Option<(usize, usize)> {
    // The least and the most: `-o`, `-s` and `-t` take one to three numbers.
    Some(match word {
        "-blendu" | "-blendv" | "-boost" | "-texres" | "-clamp" | "-bm" | "-imfchan" | "-type" | "-cc" => (1, 1),
        "-mm" => (2, 2),
        "-o" | "-s" | "-t" => (1, 3),
        _ => return None,
    })
}

/// The first word of `s`, and what follows it.
fn first_word(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    s.split_at(s.find(|c: char| c.is_ascii_whitespace()).unwrap_or(s.len()))
}

/// A picture's path, after its options. A path may hold spaces, and starts at the first word that is neither an option
/// nor an option's number.
fn picture(mut rest: &str) -> Option<String> {
    loop {
        let (word, after) = first_word(rest);
        let Some((least, most)) = option_words(word) else { break };
        rest = after;
        for k in 0..most {
            let (word, after) = first_word(rest);
            if k >= least && word.parse::<f32>().is_err() {
                break;
            }
            rest = after;
        }
    }
    let path = rest.trim().trim_matches('"').replace('\\', "/");
    (!path.is_empty()).then_some(path)
}

fn number(rest: &str) -> Option<f32> {
    first_word(rest).0.parse::<f32>().ok().filter(|v| v.is_finite())
}

/// `r g b`, or `r` alone for a grey. The `spectral` and `xyz` forms aren't read.
fn colour(rest: &str) -> Option<[f32; 3]> {
    let mut words = rest.split_ascii_whitespace().map(|w| w.parse::<f32>().ok().filter(|v| v.is_finite()));
    let r = words.next()??;
    match (words.next(), words.next()) {
        (None, _) => Some([r; 3]),
        (Some(Some(g)), Some(Some(b))) => Some([r, g, b]),
        _ => None,
    }
}

/// The materials of a `.mtl` file, by name. A name given twice keeps the first, as most readers do.
pub fn parse(bytes: &[u8]) -> HashMap<String, Material> {
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_BYTES)]);
    let mut all: HashMap<String, Material> = HashMap::new();
    let mut now: Option<(String, Material)> = None;
    let mut keep = |done: Option<(String, Material)>| {
        let Some((name, mut m)) = done else { return };
        // Some exporters write a black colour beside a picture that is meant to show as it is.
        if !m.maps.color.is_empty() && m.color == [0.0; 3] {
            m.color = [1.0; 3];
        }
        if all.len() < MAX_MATERIALS {
            all.entry(name).or_insert(m);
        }
    };
    for raw in text.lines() {
        let (key, rest) = first_word(raw.split('#').next().unwrap_or(""));
        if key == "newmtl" {
            let name = rest.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
            keep(now.replace((name, Material::default())));
            continue;
        }
        let Some((_, m)) = &mut now else { continue };
        let share = |v: Option<f32>, to: &mut f32| *to = v.map_or(*to, |v| v.clamp(0.0, 1.0));
        match key {
            "Kd" => m.color = colour(rest).map_or(m.color, |c| c.map(|v| v.clamp(0.0, 1.0))),
            "Ke" => m.emissive = colour(rest).map_or(m.emissive, |c| c.map(|v| v.max(0.0))),
            "d" => share(number(rest.trim_start().trim_start_matches("-halo")), &mut m.opacity),
            "Tr" => share(number(rest).map(|v| 1.0 - v), &mut m.opacity),
            "Ns" => share(number(rest).map(|v| 1.0 - v.max(0.0).sqrt() / 30.0), &mut m.roughness),
            "Pr" => share(number(rest), &mut m.roughness),
            "Pm" => share(number(rest), &mut m.metalness),
            _ => {
                let map = match key {
                    "map_Kd" => &mut m.maps.color,
                    "map_Ke" => &mut m.maps.emissive,
                    "map_d" => &mut m.maps.opacity,
                    "map_Pr" => &mut m.maps.roughness,
                    "map_Pm" => &mut m.maps.metalness,
                    "norm" | "map_Bump" | "map_bump" | "bump" => &mut m.maps.normal,
                    _ => continue,
                };
                if let Some(path) = picture(rest) {
                    *map = path;
                }
            }
        }
    }
    keep(now);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blender_material_reads_as_it_was_made() {
        let all = parse(
            b"# Blender 4.2\nnewmtl Old Brick\nNs 225.000000\nKa 1 1 1\nKd 0.5 0.25 0.125\nKs 0.5 0.5 0.5\nKe 0 2 0\n\
Ni 1.45\nd 0.75\nillum 2\nmap_Kd textures\\old brick.png\nmap_Bump -bm 1.000000 textures/normal.png\n\
newmtl Plain\nPr 0.2\nPm 1\n",
        );
        assert_eq!(all.len(), 2);
        let m = &all["Old Brick"];
        assert_eq!((m.color, m.emissive, m.opacity), ([0.5, 0.25, 0.125], [0.0, 2.0, 0.0], 0.75));
        assert!((m.roughness - 0.5).abs() < 1e-6, "Ns 225 is roughness 0.5: {}", m.roughness);
        assert_eq!((m.maps.color.as_str(), m.maps.normal.as_str()), ("textures/old brick.png", "textures/normal.png"));
        assert_eq!((all["Plain"].roughness, all["Plain"].metalness), (0.2, 1.0));
    }

    #[test]
    fn a_picture_s_options_are_not_its_name() {
        assert_eq!(picture(" -s 1 1 1 -o 0.5 -mm 0 1 2 wood.png").as_deref(), Some("2 wood.png"));
        assert_eq!(picture(" -clamp on \"a b.png\" ").as_deref(), Some("a b.png"));
        assert_eq!(picture("-s 1"), None);
        assert_eq!(picture(""), None);
    }

    #[test]
    fn what_is_wrong_keeps_its_default() {
        let all = parse(b"Kd 1 1 1\nnewmtl a\nKd 1 x 0\nKe spectral f.rfl\nd nan\nNs -4\nTr\nnewmtl a\nKd 0 0 1\n");
        assert_eq!(all.len(), 1, "the lines before any name belong to none");
        let want = Material { roughness: 1.0, ..Material::default() };
        assert_eq!(all["a"], want, "and the first of two with one name counts");
    }

    #[test]
    fn a_black_colour_doesn_t_black_out_its_picture() {
        let all = parse(b"newmtl a\nKd 0 0 0\nmap_Kd a.png\nnewmtl b\nKd 0 0 0\n");
        assert_eq!((all["a"].color, all["b"].color), ([1.0; 3], [0.0; 3]));
    }
}
