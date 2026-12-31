//! Reads system font files without copying them.

use core_text::font::CTFont;
use gpui::FontData;
use memmap2::Mmap;
use std::{fs::File, mem::MaybeUninit, os::fd::AsRawFd, sync::Arc};

const NAME: u32 = u32::from_be_bytes(*b"name");
const HEAD: u32 = u32::from_be_bytes(*b"head");

/// Maps the file that contains `font`, if it is on the read-only system volume.
///
/// The mapping's pages are shared and reclaimable, unlike a copy, which would take
/// about 190 MB for Apple Color Emoji. Returns `None` for other fonts: a file that can
/// be truncated while it is mapped would crash the process on its next access.
pub(crate) fn map_system_font(font: &CTFont) -> Option<FontData> {
    let file = File::open(font.url()?.to_path()?).ok()?;
    if !is_on_system_volume(&file) {
        return None;
    }
    // SAFETY: The file is on the root volume, which is mounted read-only, so its contents
    // can't change and the volume can't be unmounted while this process runs.
    let data = unsafe { Mmap::map(&file) }.ok()?;
    let index = face_index(&data, font)?;
    Some(FontData {
        data: Arc::new(data),
        index,
    })
}

fn is_on_system_volume(file: &File) -> bool {
    let mut stats = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: The descriptor is open and `stats` is writable.
    if unsafe { libc::fstatfs(file.as_raw_fd(), stats.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: `fstatfs` succeeded, so it initialized `stats`.
    let flags = unsafe { stats.assume_init() }.f_flags;
    let required = (libc::MNT_RDONLY | libc::MNT_ROOTFS) as u32;
    flags & required == required
}

/// Finds the only face in `file` with the same names and header as `font`. Core Text
/// doesn't expose the index of a face within a collection.
fn face_index(file: &[u8], font: &CTFont) -> Option<u32> {
    let name = font.get_font_table(NAME)?;
    let head = font.get_font_table(HEAD)?;
    let mut matches = face_offsets(file)?
        .into_iter()
        .zip(0..)
        .filter(|(offset, _)| {
            table(file, *offset, NAME) == Some(name.bytes())
                && table(file, *offset, HEAD) == Some(head.bytes())
        });
    let (_, index) = matches.next()?;
    matches.next().is_none().then_some(index)
}

/// Returns where the table directory of each face starts.
fn face_offsets(file: &[u8]) -> Option<Vec<usize>> {
    if !file.starts_with(b"ttcf") {
        return Some(vec![0]);
    }
    let count = read_u32(file, 8)? as usize;
    let offsets = file.get(12..)?.get(..count.checked_mul(4)?)?;
    let (offsets, _) = offsets.as_chunks::<4>();
    Some(
        offsets
            .iter()
            .map(|offset| u32::from_be_bytes(*offset) as usize)
            .collect(),
    )
}

fn table(file: &[u8], face: usize, tag: u32) -> Option<&[u8]> {
    let directory = file.get(face..)?;
    let count = u16::from_be_bytes(*directory.get(4..)?.first_chunk()?);
    let records = directory.get(12..)?.get(..usize::from(count) * 16)?;
    let (records, _) = records.as_chunks::<16>();
    let record = records
        .iter()
        .find(|record| record.starts_with(&tag.to_be_bytes()))?;
    let offset = read_u32(record, 8)? as usize;
    let length = read_u32(record, 12)? as usize;
    file.get(offset..)?.get(..length)
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes(*data.get(offset..)?.first_chunk()?))
}
