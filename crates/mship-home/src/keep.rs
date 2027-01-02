//! The UI's own choices, kept over a restart in one small file.
//!
//! mship-home runs as the session's user, who can't write where mothershipd keeps its settings, so the file lies in that user's
//! home, which an image update leaves alone. Where it lies is given from outside: a simulation and the tests keep nothing.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ui::keyboard::Lang;

/// Where it is on a phone.
pub fn place() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(|h| Path::new(&h).join(".config/mothership/ui.json"))
}

/// How large text and buttons are. Normal is what the theme says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Size {
    Small,
    #[default]
    Normal,
    Large,
}

impl Size {
    pub const ALL: [Size; 3] = [Size::Small, Size::Normal, Size::Large];

    pub fn name(self) -> &'static str {
        match self {
            Size::Small => "small",
            Size::Normal => "normal",
            Size::Large => "large",
        }
    }

    pub fn named(name: &str) -> Option<Size> {
        Size::ALL.into_iter().find(|s| s.name() == name)
    }

    /// The screen's width in dp, from the theme's: more of them draw everything smaller.
    pub fn width_dp(self, theme: f32) -> f32 {
        match self {
            Size::Small => theme * (430.0 / 393.0),
            Size::Normal => theme,
            Size::Large => theme * (350.0 / 393.0),
        }
    }
}

/// A language as the file has it.
fn code(l: Lang) -> &'static str {
    match l {
        Lang::English => "en",
        Lang::German => "de",
    }
}

fn lang(c: &str) -> Option<Lang> {
    [Lang::English, Lang::German].into_iter().find(|&l| code(l) == c)
}

/// What is in the file. What it doesn't say is as built in.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
struct Choices {
    size: Size,
    /// the keyboard's language in use
    keyboard: Option<String>,
    /// those its globe key goes through; empty: as built in
    keyboards: Vec<String>,
}

impl Choices {
    /// Each value by itself: one that isn't known here (another version's) is as built in, and the others stay.
    fn read(text: &str) -> serde_json::Result<Choices> {
        let v: BTreeMap<String, Value> = serde_json::from_str(text)?;
        let word = |v: &Value| v.as_str().map(String::from);
        Ok(Choices {
            size: v.get("size").and_then(|s| Size::deserialize(s).ok()).unwrap_or_default(),
            keyboard: v.get("keyboard").and_then(word),
            keyboards: v.get("keyboards").and_then(Value::as_array).into_iter().flatten().filter_map(word).collect(),
        })
    }
}

/// The choices, and the file they are kept in. The default keeps nothing.
#[derive(Debug, Default)]
pub struct Keep {
    path: Option<PathBuf>,
    choices: Choices,
}

impl Keep {
    /// Without a file, or with one that can't be read, everything is as built in.
    pub fn open(path: Option<PathBuf>) -> Keep {
        let choices = path.as_ref().and_then(|p| match std::fs::read_to_string(p) {
            Ok(text) => Choices::read(&text).map_err(|e| log::warn!("{}: {e}: as built in", p.display())).ok(),
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("{}: {e}: as built in", p.display());
                }
                None
            }
        });
        Keep { path, choices: choices.unwrap_or_default() }
    }

    pub fn size(&self) -> Size {
        self.choices.size
    }

    pub fn set_size(&mut self, size: Size) {
        if self.choices.size != size {
            self.choices.size = size;
            self.save();
        }
    }

    pub fn lang(&self) -> Option<Lang> {
        self.choices.keyboard.as_deref().and_then(lang)
    }

    pub fn langs(&self) -> Vec<Lang> {
        self.choices.keyboards.iter().filter_map(|c| lang(c)).collect()
    }

    pub fn set_lang(&mut self, l: Lang) {
        if self.lang() != Some(l) {
            self.choices.keyboard = Some(code(l).into());
            self.save();
        }
    }

    /// The whole file anew and in its place at once: a phone that loses power keeps the old one or the new one.
    fn save(&self) {
        let Some(path) = &self.path else { return };
        let write = || -> std::io::Result<()> {
            if let Some(folder) = path.parent() {
                std::fs::create_dir_all(folder)?;
            }
            let new = path.with_extension("new");
            let mut f = std::fs::File::create(&new)?;
            f.write_all(&serde_json::to_vec_pretty(&self.choices)?)?;
            f.sync_all()?;
            std::fs::rename(&new, path)
        };
        if let Err(e) = write() {
            log::warn!("{}: {e}: gone at the next start", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of the test's own, empty.
    fn folder(name: &str) -> PathBuf {
        let f = std::env::temp_dir().join(format!("mship-keep-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&f);
        f
    }

    #[test]
    fn what_is_chosen_is_there_after_a_restart() {
        let f = folder("restart");
        let file = f.join("a/b/ui.json");
        let mut k = Keep::open(Some(file.clone()));
        assert_eq!((k.size(), k.lang(), k.langs()), (Size::Normal, None, vec![]));
        k.set_size(Size::Large);
        k.set_lang(Lang::German);
        let k = Keep::open(Some(file.clone()));
        assert_eq!((k.size(), k.lang()), (Size::Large, Some(Lang::German)));
        // nothing is left beside it
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
        std::fs::remove_dir_all(f).unwrap();
    }

    #[test]
    fn a_broken_file_means_as_built_in_and_is_mended_by_the_next_choice() {
        let f = folder("broken");
        std::fs::create_dir_all(&f).unwrap();
        let file = f.join("ui.json");
        for text in ["", "{", "[1]", r#"{"size":"huge"}"#] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(Keep::open(Some(file.clone())).size(), Size::Normal, "{text:?}");
        }
        std::fs::write(&file, r#"{"size":"small","keyboard":"xx","keyboards":["de","??"],"later":1}"#).unwrap();
        let mut k = Keep::open(Some(file.clone()));
        assert_eq!((k.size(), k.lang(), k.langs()), (Size::Small, None, vec![Lang::German]));
        std::fs::write(&file, "{").unwrap();
        k.set_size(Size::Large);
        assert_eq!(Keep::open(Some(file)).size(), Size::Large);
        std::fs::remove_dir_all(f).unwrap();
    }

    #[test]
    fn a_value_it_doesnt_know_leaves_the_others() {
        let f = folder("unknown");
        std::fs::create_dir_all(&f).unwrap();
        let file = f.join("ui.json");
        std::fs::write(&file, r#"{"size":"huge","keyboard":"de","keyboards":["de",7,"en"]}"#).unwrap();
        let mut k = Keep::open(Some(file.clone()));
        assert_eq!((k.size(), k.lang(), k.langs()), (Size::Normal, Some(Lang::German), vec![Lang::German, Lang::English]));
        // and the next choice doesn't lose them
        k.set_size(Size::Large);
        let k = Keep::open(Some(file.clone()));
        assert_eq!((k.size(), k.lang(), k.langs()), (Size::Large, Some(Lang::German), vec![Lang::German, Lang::English]));
        std::fs::write(&file, r#"{"size":"large","keyboard":5,"keyboards":"de"}"#).unwrap();
        let k = Keep::open(Some(file));
        assert_eq!((k.size(), k.lang(), k.langs()), (Size::Large, None, vec![]));
        std::fs::remove_dir_all(f).unwrap();
    }

    #[test]
    fn without_a_file_or_where_none_can_be_it_only_holds_them() {
        let mut k = Keep::default();
        k.set_size(Size::Small);
        assert_eq!(k.size(), Size::Small);
        let mut k = Keep::open(Some("/proc/nowhere/ui.json".into()));
        k.set_size(Size::Large);
        assert_eq!(k.size(), Size::Large);
    }

    #[test]
    fn normal_is_the_themes_own_width() {
        assert_eq!(Size::ALL.map(|s| s.width_dp(393.0).round()), [430.0, 393.0, 350.0]);
        assert!(Size::ALL.iter().all(|s| Size::named(s.name()) == Some(*s)));
    }
}
