// SPDX-License-Identifier: GPL-2.0-only
//! plinius-nvram: set up the device data of this phone from its own flash.
//!
//! The modem reads its calibration and IMEI through the CCCI FS channel
//! from nvdata/md (drive Z:), protect_f/md (X:) and protect_s/md (Y:), which
//! plinius-modemd serves from /var/lib/modem. The stock nvdata partition of
//! the phone is empty; Android restores it from the "bin region" copy in the
//! nvram partition, so do the same here, and copy protect_f/protect_s from
//! the protect1/protect2 ext4 partitions (mounted read-only).
//!
//! The WiFi calibration and MAC address are the file nvdata/APCFG/APRDEB/WIFI
//! of that tree; the mt7921_soc driver loads it as the firmware file
//! mediatek/mt6878-wifi-nvram.bin. It goes under /lib/firmware/postmarketos,
//! the firmware path postmarketOS keeps for files that are not packaged, and
//! if the driver failed to probe without it, it is bound again.
//!
//! Existing files are never overwritten: the modem keeps writing to its tree.

use std::ffi::CString;
use std::fs;
use std::io::{Error, ErrorKind, Read, Result};
use std::path::{Path, PathBuf};

const BIN_TABLE: usize = 0x40;
const BIN_DATA: usize = 0x20000;
const ENTRY: usize = 0x8c;
const BIN_REGION_MAX: u64 = 0x400_0000;
const VENDOR_PREFIX: &str = "/mnt/vendor/";

const WIFI_SRC: &str = "nvdata/APCFG/APRDEB/WIFI";
const WIFI_DRIVER: &str = "/sys/bus/platform/drivers/mt7921_soc";
const WIFI_COMPATIBLE: &str = "mediatek,mt6878-wifi";

struct Args {
    root: PathBuf,
    wifi: PathBuf,
}

fn usage() -> ! {
    eprintln!(
        "usage: plinius-nvram [--root DIR] [--wifi FILE]\n\
         \n  --root DIR    modem NVRAM root (default /var/lib/modem)\
         \n  --wifi FILE   WiFi NVRAM firmware file (default\
         \n                /lib/firmware/postmarketos/mediatek/mt6878-wifi-nvram.bin)"
    );
    std::process::exit(2);
}

fn parse_args() -> Args {
    let mut a = Args {
        root: "/var/lib/modem".into(),
        wifi: "/lib/firmware/postmarketos/mediatek/mt6878-wifi-nvram.bin".into(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(o) = it.next() {
        match o.as_str() {
            "--root" => a.root = it.next().unwrap_or_else(|| usage()).into(),
            "--wifi" => a.wifi = it.next().unwrap_or_else(|| usage()).into(),
            _ => usage(),
        }
    }
    a
}

/// The block device of the UFS partition named `name`.
fn partition(name: &str) -> Result<PathBuf> {
    for e in fs::read_dir("/sys/class/block")? {
        let e = e?;
        let uevent = fs::read_to_string(e.path().join("uevent")).unwrap_or_default();
        if uevent.lines().any(|l| l.strip_prefix("PARTNAME=") == Some(name)) {
            return Ok(Path::new("/dev").join(e.file_name()));
        }
    }
    Err(Error::new(ErrorKind::NotFound, format!("no partition {name}")))
}

fn u32_at(d: &[u8], off: usize) -> usize {
    u32::from_le_bytes(d[off..off + 4].try_into().unwrap()) as usize
}

/// Write the files of the nvram partition's bin region below `out`.
fn extract_bin_region(dev: &Path, out: &Path) -> Result<usize> {
    let mut d = Vec::new();
    fs::File::open(dev)?.take(BIN_REGION_MAX).read_to_end(&mut d)?;
    if d.len() < BIN_DATA {
        return Err(Error::new(ErrorKind::InvalidData, "nvram partition too small"));
    }
    let (table_size, data_size) = (u32_at(&d, 0), u32_at(&d, 4));
    let mut n = 0;
    for i in 0..table_size / ENTRY {
        let off = BIN_TABLE + i * ENTRY;
        if off + ENTRY > BIN_DATA {
            break;
        }
        let (foff, size) = (u32_at(&d, off + 4), u32_at(&d, off + 8));
        let name = &d[off + 12..off + ENTRY];
        let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
        let Some(rel) = std::str::from_utf8(name).ok().and_then(|p| p.strip_prefix(VENDOR_PREFIX))
        else {
            continue;
        };
        if foff + size > data_size
            || BIN_DATA + foff + size > d.len()
            || rel.split('/').any(|c| c.is_empty() || c == "." || c == "..")
        {
            continue;
        }
        let dst = out.join(rel);
        fs::create_dir_all(dst.parent().unwrap())?;
        fs::write(&dst, &d[BIN_DATA + foff..BIN_DATA + foff + size])?;
        n += 1;
    }
    if n == 0 {
        return Err(Error::new(ErrorKind::InvalidData, "no files in the nvram bin region"));
    }
    Ok(n)
}

fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for e in fs::read_dir(src)? {
        let e = e?;
        let (s, d) = (e.path(), dst.join(e.file_name()));
        let t = e.file_type()?;
        if t.is_dir() {
            copy_tree(&s, &d)?;
        } else if t.is_file() {
            fs::copy(&s, &d)?;
        }
    }
    Ok(())
}

fn cstr(p: &Path) -> CString {
    CString::new(p.as_os_str().as_encoded_bytes()).unwrap()
}

/// Copy the md directory of an ext4 partition, mounted read-only without
/// replaying its journal, to `dst`.
fn copy_md_dir(part: &str, mnt: &Path, dst: &Path) -> Result<()> {
    let dev = partition(part)?;
    fs::create_dir_all(mnt)?;
    let (src, target) = (cstr(&dev), cstr(mnt));
    let (fstype, opts) = (CString::new("ext4").unwrap(), CString::new("noload").unwrap());
    // SAFETY: valid NUL-terminated strings that outlive the call
    let r = unsafe {
        libc::mount(
            src.as_ptr(),
            target.as_ptr(),
            fstype.as_ptr(),
            libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
            opts.as_ptr().cast(),
        )
    };
    if r != 0 {
        return Err(Error::last_os_error());
    }
    let res = copy_tree(&mnt.join("md"), dst);
    // SAFETY: as above
    unsafe { libc::umount2(target.as_ptr(), 0) };
    let _ = fs::remove_dir(mnt);
    res
}

fn import_modem(root: &Path) -> Result<()> {
    let tmp = root.with_extension("new");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp)?;
    let n = extract_bin_region(&partition("nvram")?, &tmp)?;
    println!("nvram: {n} files from the bin region");
    let mnt = Path::new("/run/plinius-nvram");
    copy_md_dir("protect1", mnt, &tmp.join("protect_f/md"))?;
    copy_md_dir("protect2", mnt, &tmp.join("protect_s/md"))?;
    for d in ["nvdata/md", "nvdata/md_cmn", "protect_f/md", "protect_s/md", "nvcfg"] {
        fs::create_dir_all(tmp.join(d))?;
    }
    let tmp_c = cstr(&tmp);
    // SAFETY: valid NUL-terminated string
    unsafe { libc::chmod(tmp_c.as_ptr(), 0o700) };
    if root.exists() {
        fs::remove_dir(root)?; // empty, checked by the caller
    }
    fs::rename(&tmp, root)
}

/// True if `root` already holds a modem tree; an empty directory (as left
/// by the OpenRC service's checkpath) does not count.
fn modem_present(root: &Path) -> bool {
    fs::read_dir(root).map(|mut d| d.next().is_some()).unwrap_or(false)
}

/// Bind the WiFi device if the driver is loaded and failed to probe it.
fn rebind_wifi() {
    let Ok(devs) = fs::read_dir("/sys/bus/platform/devices") else { return };
    for e in devs.flatten() {
        let p = e.path();
        let compat = fs::read(p.join("of_node/compatible")).unwrap_or_default();
        if !compat.split(|&b| b == 0).any(|c| c == WIFI_COMPATIBLE.as_bytes()) {
            continue;
        }
        if p.join("driver").exists() || !Path::new(WIFI_DRIVER).exists() {
            return;
        }
        let name = e.file_name();
        match fs::write(Path::new(WIFI_DRIVER).join("bind"), name.as_encoded_bytes()) {
            Ok(()) => println!("wifi: bound {}", name.to_string_lossy()),
            Err(err) => eprintln!("wifi: bind {}: {err}", name.to_string_lossy()),
        }
        return;
    }
}

fn install_wifi(root: &Path, wifi: &Path) -> Result<bool> {
    if wifi.exists() {
        return Ok(false);
    }
    let data = fs::read(root.join(WIFI_SRC))?;
    fs::create_dir_all(wifi.parent().unwrap())?;
    let tmp = wifi.with_extension("new");
    fs::write(&tmp, data)?;
    fs::rename(&tmp, wifi)?;
    println!("wifi: wrote {}", wifi.display());
    Ok(true)
}

fn main() {
    let a = parse_args();
    let mut ok = true;
    if modem_present(&a.root) {
        println!("modem: {} exists, kept", a.root.display());
    } else {
        match import_modem(&a.root) {
            Ok(()) => println!("modem: imported into {}", a.root.display()),
            Err(e) => {
                eprintln!("modem: import failed: {e}");
                ok = false;
            }
        }
    }
    match install_wifi(&a.root, &a.wifi) {
        Ok(true) => rebind_wifi(),
        Ok(false) => {}
        Err(e) => {
            eprintln!("wifi: {e}");
            ok = false;
        }
    }
    std::process::exit(if ok { 0 } else { 1 });
}
