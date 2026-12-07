use super::*;

use super::*;

pub(super) use aios_core::SUL_DB;

pub(super) use std::path::Path;

fn write_synthetic_sweep_db(
    dir: &Path,
    name: &str,
    dbnum: u32,
    db_type: &str,
    sesno: u32,
    extra_bytes: usize,
) -> PathBuf {
    const WORDS_PER_PAGE: u32 = 64;
    const PAGE_BYTES: usize = WORDS_PER_PAGE as usize * 4;
    let put_be = |page: &mut [u8], offset: usize, value: u32| {
        page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    };
    let element_word0 = (dbnum & 0x1FFF) | (1 << 13) | ((dbnum & 0x3E000) << 13);
    let mut pages = vec![vec![0_u8; PAGE_BYTES]; 4];
    put_be(&mut pages[0], 0x04, 2);
    put_be(&mut pages[0], 0x08, dbnum);
    put_be(&mut pages[0], 0x20, e3d_attlib::db1_hash(db_type));
    put_be(&mut pages[0], 0x28, 1);
    put_be(&mut pages[0], 0x2C, 1);
    put_be(&mut pages[0], 0x30, 1);
    put_be(&mut pages[0], 0x34, WORDS_PER_PAGE);
    put_be(&mut pages[0], 0x38, element_word0);
    put_be(&mut pages[1], 0x00, 3);
    put_be(&mut pages[1], 0x04, u32::MAX);
    put_be(&mut pages[1], 0x0C, sesno);
    put_be(&mut pages[1], 0x1C, 2);
    put_be(&mut pages[1], 0x20, 1);
    put_be(&mut pages[2], 0x00, 5);
    let mut bytes = pages.concat();
    bytes.resize(bytes.len() + extra_bytes, 0);
    let path = dir.join(name);
    std::fs::write(&path, bytes).expect("write synthetic sweep db");
    path
}

mod part1;
mod part2;
mod extra;
