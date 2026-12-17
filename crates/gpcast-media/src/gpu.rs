use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gpu {
    pub render_node: PathBuf,
    pub pci_address: String,
    pub vendor: u16,
    pub device: u16,
    pub vram_bytes: u64,
}

impl Gpu {
    fn from_sysfs(entry: &Path) -> Option<Self> {
        let name = entry.file_name()?.to_str()?;
        name.strip_prefix("renderD")?.parse::<u32>().ok()?;
        let pci = entry.join("device").canonicalize().ok()?;
        let hex = |key| {
            let text = fs::read_to_string(pci.join(key)).ok()?;
            u16::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
        };
        Some(Self {
            render_node: Path::new("/dev/dri").join(name),
            pci_address: pci.file_name()?.to_str()?.to_owned(),
            vendor: hex("vendor")?,
            device: hex("device")?,
            vram_bytes: fs::read_to_string(pci.join("mem_info_vram_total"))
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or_default(),
        })
    }

    fn discrete_amd(&self) -> bool {
        // Navi 23 can be runtime suspended with no readable memory counter.
        // Cezanne and Renoir have configurable UMA reservations.
        self.vendor == 0x1002
            && match self.device {
                0x73ff | 0x73df | 0x73ef => true,
                0x1638 | 0x1636 | 0x164c => false,
                _ => self.vram_bytes >= 2 << 30,
            }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GpuSelector {
    /// Override auto selection with a render node (including by-path symlinks).
    pub drm_device: Option<PathBuf>,
}

impl GpuSelector {
    pub fn enumerate() -> io::Result<Vec<Gpu>> {
        Ok(fs::read_dir("/sys/class/drm")?
            .flatten()
            .filter_map(|entry| Gpu::from_sysfs(&entry.path()))
            .collect())
    }

    pub fn select(&self) -> io::Result<Option<Gpu>> {
        self.choose(Self::enumerate()?)
    }

    fn choose(&self, gpus: Vec<Gpu>) -> io::Result<Option<Gpu>> {
        if let Some(path) = &self.drm_device {
            let node = path.canonicalize().unwrap_or_else(|_| path.clone());
            return gpus
                .into_iter()
                .find(|gpu| gpu.render_node == node)
                .map(Some)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown DRM render node"));
        }
        Ok(gpus
            .into_iter()
            .filter(Gpu::discrete_amd)
            .max_by_key(|gpu| (gpu.device == 0x73ff, gpu.vram_bytes)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_ignores_node_order_and_uma_size() {
        let apu = Gpu {
            render_node: "/dev/dri/renderD130".into(),
            pci_address: "0000:08:00.0".into(),
            vendor: 0x1002,
            device: 0x1638,
            vram_bytes: 8 << 30,
        };
        let navi = Gpu {
            render_node: "/dev/dri/renderD137".into(),
            pci_address: "0000:03:00.0".into(),
            device: 0x73ff,
            vram_bytes: 0,
            ..apu.clone()
        };
        let gpus = vec![apu.clone(), navi.clone()];
        let auto = GpuSelector::default();
        assert_eq!(auto.choose(gpus.clone()).unwrap(), Some(navi));
        assert_eq!(auto.choose(vec![apu.clone()]).unwrap(), None);
        let manual = GpuSelector {
            drm_device: Some(apu.render_node.clone()),
        };
        assert_eq!(manual.choose(gpus).unwrap(), Some(apu));
    }

    #[test]
    fn enumerates_pci_render_nodes_when_present() {
        let Ok(gpus) = GpuSelector::enumerate() else {
            return;
        };
        for gpu in &gpus {
            assert!(
                gpu.render_node
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("renderD")
            );
            assert!(gpu.pci_address.contains(':'));
        }
        if gpus
            .iter()
            .any(|g| (g.vendor, g.device) == (0x1002, 0x73ff))
        {
            assert_eq!(
                GpuSelector::default().choose(gpus).unwrap().unwrap().device,
                0x73ff
            );
        }
    }
}
