//! A VM package's `mothership-package.json` (docs/vm-packages.md): its id and version, its disks, what an update keeps.

use std::collections::BTreeSet;
use std::path::Path;

use mship_disk::{Disk, Kind};
use serde_json::Value;

use crate::manifest::{Manifest, inside};
use crate::programs;

pub const FILE: &str = "mothership-package.json";

#[derive(Debug, Clone)]
pub struct Package {
    pub id: String,
    pub version: String,
    /// files and folders that are the user's once the VM has them (its disks always are)
    pub keep: Vec<String>,
    /// a program of the package that writes the phone's own settings into a disk just made
    pub install: Option<String>,
    /// the programs its steps run on the phone; None: it doesn't say
    pub host_programs: Option<Vec<String>>,
    pub disks: Vec<Disk>,
}

pub fn load(dir: &Path) -> Result<Package, String> {
    let p = dir.join(FILE);
    let e = |e: String| format!("{}: {e}", p.display());
    let v = serde_json::from_str(&std::fs::read_to_string(&p).map_err(|x| e(x.to_string()))?).map_err(|x| e(x.to_string()))?;
    parse(&v).map_err(e)
}

pub fn parse(v: &Value) -> Result<Package, String> {
    if v.get("disks").is_none() {
        return Err("the package is too old for this mothershipOS: it doesn't say what its disks look like (\"disks\"). Get a newer one".into());
    }
    let text = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(String::from).ok_or(format!("needs \"{k}\""));
    let p = Package {
        id: text("id")?,
        version: text("version")?,
        keep: v["keep"].as_array().into_iter().flatten().filter_map(|k| k.as_str().map(String::from)).collect(),
        install: v["install"].as_str().map(String::from),
        host_programs: programs::listed(&v["host_programs"]),
        disks: mship_disk::parse(&v["disks"]).map_err(|e| format!("{e:#}"))?,
    };
    match p.keep.iter().chain(&p.install).find(|f| !inside(f)) {
        Some(bad) => Err(format!("{bad:?} is not a path inside the package")),
        None => Ok(p),
    }
}

impl Package {
    /// Is this path (relative to the VM's directory) the user's, once it is there?
    pub fn users(&self, rel: &str) -> bool {
        self.keep.iter().any(|k| rel == k || rel.starts_with(&format!("{k}/"))) || self.disks.iter().any(|d| d.file == rel)
    }

    /// The files the VM is made of, as the package and its vm.json name them (without the user's).
    pub fn files(&self, m: &Manifest) -> BTreeSet<String> {
        let boot = m.data.get("boot").and_then(Value::as_object).into_iter().flatten().filter(|(k, _)| *k != "params").filter_map(|(_, f)| f.as_str());
        let images = self.disks.iter().flat_map(|d| match &d.kind {
            Kind::Parts(p) => p.iter().filter_map(|p| p.image.as_deref()).collect(),
            Kind::Whole { .. } => vec![],
        });
        ["vm.json", FILE].into_iter().chain(boot).chain(images).chain(self.install.as_deref())
            .filter(|f| !self.users(f)).map(String::from).collect()
    }
}
