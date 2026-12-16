//! Disk-backed Reed–Solomon recovery for PAR 2.0 input slices.

use crate::{gf16, md5::Md5, repair_packets::RecoverySet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

const TILE: usize = 64 * 1024;
const MAX_MISSING: usize = 256;

#[derive(Debug, thiserror::Error)]
pub enum RepairError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("insufficient recovery blocks")]
    Insufficient,
    #[error("reconstructed data failed verification")]
    Corrupt,
    #[error("recovery stopped")]
    Cancelled,
    #[error("recovery exceeds resource limits")]
    TooLarge,
}

#[derive(Clone, Copy)]
struct Slice {
    number: usize,
    offset: u64,
    len: u64,
}

/// Repair scratch copies in place. `paths` corresponds to `set.files` in Main
/// packet order. Only use the output after verification succeeds.
pub fn repair_files(
    set: &RecoverySet,
    paths: &[PathBuf],
    cancelled: impl Fn() -> bool,
) -> Result<(), RepairError> {
    if set.slice_size == 0 || !set.slice_size.is_multiple_of(4) || paths.len() != set.files.len() {
        return Err(RepairError::Invalid(
            "invalid PAR2 slice size or path count",
        ));
    }
    let mut buffer = vec![0u8; TILE];
    let mut missing = Vec::new();
    let mut known = Vec::with_capacity(paths.len());
    let mut verified = Vec::with_capacity(paths.len());
    let mut number = 0;
    for (index, (file, path)) in set.files.iter().zip(paths).enumerate() {
        check_cancelled(&cancelled)?;
        let count = file.size.div_ceil(set.slice_size);
        if count > (gf16::MAX_INPUT_SLICES - number) as u64 || count != file.checksums.len() as u64
        {
            return Err(RepairError::Invalid("invalid PAR2 slice count"));
        }
        let mut input = File::open(path)?;
        if input.metadata()?.len() != file.size {
            return Err(RepairError::Corrupt);
        }
        let mut good = Vec::with_capacity(count as usize);
        let mut full = Md5::new();
        for (i, &(expected_md5, expected_crc)) in file.checksums.iter().enumerate() {
            let offset = i as u64 * set.slice_size;
            let len = (file.size - offset).min(set.slice_size);
            let slice = Slice {
                number,
                offset,
                len,
            };
            number += 1;
            let mut md5 = Md5::new();
            let mut crc = crc32fast::Hasher::new();
            let mut left = len;
            while left > 0 {
                check_cancelled(&cancelled)?;
                let take = left.min(TILE as u64) as usize;
                input.read_exact(&mut buffer[..take])?;
                full.update(&buffer[..take]);
                md5.update(&buffer[..take]);
                crc.update(&buffer[..take]);
                left -= take as u64;
            }
            buffer.fill(0);
            let mut padding = set.slice_size - len;
            while padding > 0 {
                let take = padding.min(TILE as u64) as usize;
                md5.update(&buffer[..take]);
                crc.update(&buffer[..take]);
                padding -= take as u64;
            }
            if md5.finalize() == expected_md5 && crc.finalize() == expected_crc {
                good.push(slice);
            } else {
                missing.push((index, slice));
                if missing.len() > set.recovery.len() {
                    return Err(RepairError::Insufficient);
                }
                if missing.len() > MAX_MISSING {
                    return Err(RepairError::TooLarge);
                }
            }
        }
        verified.push(full.finalize() == file.hash_full);
        known.push(good);
    }
    if missing.is_empty() {
        return verified
            .into_iter()
            .all(|ok| ok)
            .then_some(())
            .ok_or(RepairError::Corrupt);
    }

    let (selected, inverse) = select_rows(set, &missing, &cancelled)?;
    let mut residual = vec![vec![0u8; TILE]; selected.len()];
    let mut output = vec![0u8; TILE];
    let mut stripe = 0;
    while stripe < set.slice_size {
        check_cancelled(&cancelled)?;
        let width = (set.slice_size - stripe).min(TILE as u64) as usize;
        let mut parity = None;
        for (&index, row) in selected.iter().zip(&mut residual) {
            let block = &set.recovery[index];
            if parity.as_ref().is_none_or(|(path, _)| *path != &block.path) {
                parity = Some((&block.path, File::open(&block.path)?));
            }
            let file = &mut parity.as_mut().unwrap().1;
            file.seek(SeekFrom::Start(
                block
                    .offset
                    .checked_add(stripe)
                    .ok_or(RepairError::TooLarge)?,
            ))?;
            file.read_exact(&mut row[..width])?;
        }
        for (path, slices) in paths.iter().zip(&known) {
            if slices.is_empty() {
                continue;
            }
            let mut input = File::open(path)?;
            for slice in slices {
                check_cancelled(&cancelled)?;
                let read = slice.len.saturating_sub(stripe).min(width as u64) as usize;
                if read == 0 {
                    continue;
                }
                input.seek(SeekFrom::Start(slice.offset + stripe))?;
                input.read_exact(&mut buffer[..read])?;
                for (&index, row) in selected.iter().zip(&mut residual) {
                    gf16::mul_add(
                        &mut row[..width],
                        &buffer[..read],
                        gf16::factor(slice.number, set.recovery[index].exponent),
                    );
                }
            }
        }
        let mut destination = None;
        for (&(index, slice), factors) in missing.iter().zip(&inverse) {
            let write = slice.len.saturating_sub(stripe).min(width as u64) as usize;
            if write == 0 {
                continue;
            }
            output[..width].fill(0);
            for (row, &factor) in residual.iter().zip(factors) {
                gf16::mul_add(&mut output[..width], &row[..width], factor);
            }
            if destination
                .as_ref()
                .is_none_or(|(previous, _)| *previous != index)
            {
                destination = Some((index, OpenOptions::new().write(true).open(&paths[index])?));
            }
            let file = &mut destination.as_mut().unwrap().1;
            file.seek(SeekFrom::Start(slice.offset + stripe))?;
            file.write_all(&output[..write])?;
        }
        stripe += width as u64;
    }
    // Re-check whole-file hashes, including files with no usable input slices.
    for (index, (file, path)) in set.files.iter().zip(paths).enumerate() {
        if verified[index] && !missing.iter().any(|(i, _)| *i == index) {
            continue;
        }
        let mut input = File::open(path)?;
        let mut digest = Md5::new();
        loop {
            check_cancelled(&cancelled)?;
            let read = input.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            digest.update(&buffer[..read]);
        }
        if digest.finalize() != file.hash_full {
            return Err(RepairError::Corrupt);
        }
    }
    Ok(())
}

fn select_rows(
    set: &RecoverySet,
    missing: &[(usize, Slice)],
    cancelled: &impl Fn() -> bool,
) -> Result<(Vec<usize>, Vec<Vec<u16>>), RepairError> {
    let count = missing.len();
    let mut pivots: Vec<Option<Vec<u16>>> = vec![None; count];
    let mut selected = Vec::with_capacity(count);
    let mut matrix = Vec::with_capacity(count);
    for (index, block) in set.recovery.iter().enumerate() {
        check_cancelled(cancelled)?;
        let row: Vec<_> = missing
            .iter()
            .map(|(_, slice)| gf16::factor(slice.number, block.exponent))
            .collect();
        let mut reduced = row.clone();
        for column in 0..count {
            let factor = reduced[column];
            if factor == 0 {
                continue;
            }
            if let Some(basis) = &pivots[column] {
                add_row(&mut reduced[column..], basis, factor);
            } else {
                let inverse = invert(factor);
                pivots[column] = Some(
                    reduced[column..]
                        .iter()
                        .map(|&v| gf16::gf_mul(v, inverse))
                        .collect::<Vec<_>>(),
                );
                selected.push(index);
                matrix.push(row);
                break;
            }
        }
        if selected.len() == count {
            let inverses = invert_matrix(matrix, cancelled)?;
            return Ok((selected, inverses));
        }
    }
    Err(RepairError::Insufficient)
}

fn invert_matrix(
    mut matrix: Vec<Vec<u16>>,
    cancelled: &impl Fn() -> bool,
) -> Result<Vec<Vec<u16>>, RepairError> {
    let n = matrix.len();
    for (i, row) in matrix.iter_mut().enumerate() {
        row.resize(n * 2, 0);
        row[n + i] = 1;
    }
    for column in 0..n {
        check_cancelled(cancelled)?;
        let pivot = (column..n)
            .find(|&r| matrix[r][column] != 0)
            .ok_or(RepairError::Insufficient)?;
        matrix.swap(column, pivot);
        let (before, current) = matrix.split_at_mut(column);
        let (basis, after) = current.split_first_mut().unwrap();
        let inverse = invert(basis[column]);
        for value in &mut basis[column..] {
            *value = gf16::gf_mul(*value, inverse);
        }
        for row in before.iter_mut().chain(after) {
            let factor = row[column];
            add_row(&mut row[column..], &basis[column..], factor);
        }
    }
    Ok(matrix.into_iter().map(|mut row| row.split_off(n)).collect())
}

fn add_row(row: &mut [u16], basis: &[u16], factor: u16) {
    if factor != 0 {
        for (dst, &src) in row.iter_mut().zip(basis) {
            *dst ^= gf16::gf_mul(src, factor);
        }
    }
}

fn invert(mut value: u16) -> u16 {
    let mut product = 1;
    // For nonzero x in GF(2^16), x^-1 = x^(2^16 - 2).
    for bit in 0..16 {
        if bit != 0 {
            product = gf16::gf_mul(product, value);
        }
        value = gf16::gf_mul(value, value);
    }
    product
}

fn check_cancelled(cancelled: &impl Fn() -> bool) -> Result<(), RepairError> {
    if cancelled() {
        Err(RepairError::Cancelled)
    } else {
        Ok(())
    }
}
