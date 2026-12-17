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

    fn rank(&self) -> (u8, u64) {
        // A suspended card may have no readable VRAM counter. Conversely,
        // Cezanne and Renoir can reserve several GiB of shared system RAM.
        let discrete = match (self.vendor, self.device) {
            (0x1002, 0x1638 | 0x1636 | 0x164c) => false,
            (0x1002, 0x73ff | 0x73df | 0x73ef) | (0x10de, _) => true,
            (0x8086, 0x4905..=0x4909 | 0x5690..=0x56bf | 0xe202..=0xe22f) => true,
            _ => self.vram_bytes >= 2 << 30,
        };
        if discrete {
            (3, self.vram_bytes)
        } else {
            match self.vendor {
                0x1002 => (2, 0),
                0x8086 => (1, 0),
                _ => (0, 0),
            }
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
        let mut gpus = Self::enumerate()?;
        if self.drm_device.is_none() {
            gpus.retain(|gpu| {
                fs::File::options()
                    .read(true)
                    .write(true)
                    .open(&gpu.render_node)
                    .is_ok()
            });
        }
        self.choose(gpus)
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
        Ok(gpus.into_iter().max_by(|a, b| {
            a.rank()
                .cmp(&b.rank())
                .then_with(|| b.pci_address.cmp(&a.pci_address))
        }))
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
        assert_eq!(auto.choose(vec![apu.clone()]).unwrap(), Some(apu.clone()));
        let manual = GpuSelector {
            drm_device: Some(apu.render_node.clone()),
        };
        assert_eq!(manual.choose(gpus).unwrap(), Some(apu));
    }

    #[test]
    fn ranks_discrete_by_memory_then_integrated_across_vendors() {
        let gpu = |vendor, device, vram_bytes| Gpu {
            render_node: format!("renderD{device}").into(),
            pci_address: format!("0000:01:{device:02x}.0"),
            vendor,
            device,
            vram_bytes,
        };
        let mut nodes = Vec::new();
        for candidate in [
            gpu(0x1234, 1, 0),
            gpu(0x8086, 2, 0),
            gpu(0x1002, 0x1636, 8 << 30),
            gpu(0x10de, 3, 0),
            gpu(0x1002, 0x73ff, 4 << 30),
            gpu(0x8086, 0x56a0, 8 << 30),
            gpu(0x10de, 4, 16 << 30),
        ] {
            nodes.insert(0, candidate.clone());
            assert_eq!(
                GpuSelector::default().choose(nodes.clone()).unwrap(),
                Some(candidate)
            );
        }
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
        if let Some(gpu) = GpuSelector::default().select().unwrap() {
            assert!(
                fs::File::options()
                    .read(true)
                    .write(true)
                    .open(gpu.render_node)
                    .is_ok()
            );
        }
    }
}
