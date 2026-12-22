//! The M.2 SSD divided by a person (psboot_install::partition), and the system on the partitions they chose
//! (psboot_install::Chosen): its GPT is where the PS5 kernel reads it, and its ESP is the one init makes.
use crate::m2::{self, disk_path, esp_files};
use ps5_platform::gpt::{self, Entry, Layout, PS5_HEADER_LBA};
use ps5_platform::root::M2_ROOT;
use psboot_blk::free::MARK;
use psboot_blk::root::part_path;
use psboot_install::{Chosen, Divided, Res, Root, Target, load_modules, log, named_drive, partition};
use std::fs::File;
use std::path::Path;

struct M2Drive;

static M2_DRIVE: M2Drive = M2Drive;

impl Divided for M2Drive {
    fn read(&self, f: &File, sector: u64) -> Res<(Layout, Vec<Entry>)> {
        // One where UEFI has it is the one the PS5 kernel reads there.
        if gpt::table_at(f, 1, sector).is_some() {
            return Err("its partition table is not the PS5's".into());
        }
        gpt::read_layout(f, PS5_HEADER_LBA, sector).ok_or_else(|| "it has no PS5 GPT that passes its checks".into())
    }

    fn write(&self, f: &File, sector: u64, was: &[Entry], now: &[Entry]) -> Res {
        let (l, held) = self.read(f, sector)?;
        if held != was {
            return Err("its partitions are not the ones read before; not changing it".into());
        }
        gpt::write(f, &l, now).map_err(|e| e.to_string())?;
        match self.read(f, sector)?.1 == now {
            true => Ok(()),
            false => Err("its partition table is not the one written".into()),
        }
    }

    /// init's for its label, which stage-1 looks for.
    fn name(&self, label: &str) -> Res<String> {
        Ok(if label == M2_ROOT { label.into() } else { format!("{MARK}{label}") })
    }

    fn esp(&self, disk: &str, was: &[Entry], _named: Option<&str>) -> Option<String> {
        gpt::m2_esp(was).map(|n| part_path(disk, n))
    }

    fn boot_files(&self, disk: &str, tree: &Path, root: &Root) -> Res {
        match self.esp(disk, &self.read(&open(disk)?, 512)?.1, None) {
            Some(esp) => esp_files(&esp, tree, Some(&root.label)),
            None => {
                log(&format!("{disk} has no ESP for psboot"));
                Ok(())
            }
        }
    }
}

fn open(disk: &str) -> Res<File> {
    File::open(disk).map_err(|e| format!("{disk}: {e}"))
}

/// `target=part`: only on the M.2 SSD.
pub fn target(conf: &str) -> Res<Box<dyn Target>> {
    match named_drive(conf)? {
        Some(d) if d != disk_path()? => Err(format!("{d} is not the M.2 SSD; not changing it")),
        _ => Ok(Box::new(Chosen::new(&M2_DRIVE, conf)?)),
    }
}

/// `partition DRIVE [--erase] [-- PROGRAM ARGS...]`: psboot-install's; with `erase`, the M.2 SSD first gets a table
/// with only an ESP, unless it has a Linux partition.
pub fn command(drive: &str, erase: bool, program: &[&str]) -> Res {
    let disk = disk_path()?;
    if drive != disk && format!("/dev/{drive}") != disk {
        return Err(format!("{drive} is not the M.2 SSD; not changing it"));
    }
    if erase {
        m2::init_empty()?;
    }
    // stage-1 has no modprobe.
    load_modules("partition.list");
    partition(&M2_DRIVE, &disk, program)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::m2::{layout, write_table};
    use ps5_platform::gpt::PS5_TAIL;

    #[test]
    fn the_table_of_a_divided_ssd() {
        let img = std::env::temp_dir().join(format!("ps5-divided-{}.img", std::process::id()));
        let f = File::options().read(true).write(true).create(true).truncate(true).open(&img).unwrap();
        f.set_len(8 << 30).unwrap();
        assert!(M2_DRIVE.read(&f, 512).is_err());
        let last = (8 << 30) / 512 - 1 - PS5_TAIL;
        let (start, end, _) = layout(last);
        let was = m2::parts(last, false).unwrap();
        write_table(&f, last, &was, &m2::guid().unwrap()).unwrap();
        assert_eq!(M2_DRIVE.esp("/dev/nvme0n1", &was, Some("/dev/sda1")).as_deref(), Some("/dev/nvme0n1p2"));
        let root = Entry {
            n: 1,
            kind: gpt::ROOT_X86_64.into(),
            uuid: m2::guid().unwrap(),
            name: M2_DRIVE.name("bazzite").unwrap(),
            first_lba: start,
            last_lba: end,
            attrs: gpt::NO_AUTO,
        };
        let now = [vec![root], was.clone()].concat();
        M2_DRIVE.write(&f, 512, &was, &now).unwrap();
        assert_eq!(M2_DRIVE.read(&f, 512).unwrap().1, now);
        assert_eq!(now[0].name, "psboot:bazzite");
        // Changed since it was read.
        assert!(M2_DRIVE.write(&f, 512, &was, &now).is_err());
        let _ = std::fs::remove_file(&img);
    }
}
