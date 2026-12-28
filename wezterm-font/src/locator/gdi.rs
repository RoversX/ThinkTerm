#![cfg(windows)]

use crate::locator::{FontDataSource, FontLocator, FontOrigin};
use crate::parser::{best_matching_font, parse_and_collect_font_info, ParsedFont};
use config::{
    FontAttributes, FontStretch as WTFontStretch, FontStyle as WTFontStyle,
    FontWeight as WTFontWeight,
};
use dwrote::{FontDescriptor, FontStretch, FontStyle, FontWeight};
use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, Weak};
use winapi::shared::windef::{HDC, HFONT};
use winapi::um::dwrite::*;
use winapi::um::winbase::MulDiv;
use winapi::um::wingdi::{
    CreateCompatibleDC, CreateFontIndirectW, DeleteDC, DeleteObject, GetDeviceCaps, GetFontData,
    SelectObject, FIXED_PITCH, GDI_ERROR, LF_FACESIZE, LOGFONTW, LOGPIXELSY, OUT_TT_ONLY_PRECIS,
};

/// A FontLocator implemented using the system font loading
/// functions provided by the font-loader crate.
pub struct GdiFontLocator {}

// Weak references let the last user free even a large font collection.
type LiveFonts = Mutex<Vec<Weak<Box<[u8]>>>>;

/// GDI can return the same file for different sizes, weights and faces.
/// Only share the bytes. Each handle still resolves its own face and style.
fn read_font_data(
    pool: &LiveFonts,
    size: usize,
    mut read: impl FnMut(usize, &mut [u8]) -> bool,
) -> anyhow::Result<Arc<Box<[u8]>>> {
    // Compare large fonts in chunks so a cache hit needs only a small
    // scratch buffer. Never hold the lock across a call to GDI.
    const CHUNK: usize = 256 * 1024;
    if size > CHUNK {
        let candidate = pool
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .iter()
            .filter_map(Weak::upgrade)
            .find(|data| data.len() == size);
        if let Some(data) = candidate {
            let mut scratch = vec![0; CHUNK];
            if data.chunks(CHUNK).enumerate().all(|(index, chunk)| {
                let buf = &mut scratch[..chunk.len()];
                read(index * CHUNK, buf) && buf == chunk
            }) {
                return Ok(data);
            }
        }
    }

    // A partial read can fail even when the driver supports a full read.
    // Check again under the lock in case another thread loaded the font.
    let mut bytes = vec![0; size];
    anyhow::ensure!(read(0, &mut bytes), "Failed to read the complete font");
    let mut live = pool.lock().unwrap_or_else(|err| err.into_inner());
    live.retain(|entry| entry.strong_count() > 0);
    for data in live.iter().filter_map(Weak::upgrade) {
        if data[..] == bytes[..] {
            return Ok(data);
        }
    }

    let data = Arc::new(bytes.into_boxed_slice());
    live.push(Arc::downgrade(&data));
    Ok(data)
}

unsafe fn read_selected_font(hdc: HDC) -> anyhow::Result<Arc<Box<[u8]>>> {
    // Request the whole collection for TTC faces. A zero table selects
    // the complete file for a standalone font.
    let collection = u32::from_le_bytes(*b"ttcf");
    let size = GetFontData(hdc, collection, 0, std::ptr::null_mut(), 0);
    let (table, size) = if size > 0 && size != GDI_ERROR {
        (collection, size)
    } else {
        (0, GetFontData(hdc, 0, 0, std::ptr::null_mut(), 0))
    };
    anyhow::ensure!(size > 0 && size != GDI_ERROR, "Failed to get font size");

    static LIVE: LiveFonts = Mutex::new(Vec::new());
    read_font_data(&LIVE, size as usize, |offset, buf| {
        let len = buf.len() as u32;
        GetFontData(hdc, table, offset as u32, buf.as_mut_ptr().cast(), len) == len
    })
}

fn extract_raw_font_data(font: HFONT, name: &str) -> anyhow::Result<FontDataSource> {
    anyhow::ensure!(!font.is_null(), "Failed to create font");
    let data = unsafe {
        let hdc = CreateCompatibleDC(std::ptr::null_mut());
        anyhow::ensure!(!hdc.is_null(), "Failed to create font device context");
        let previous = SelectObject(hdc, font.cast());
        if previous.is_null() {
            DeleteDC(hdc);
            anyhow::bail!("Failed to select font");
        }
        let result = read_selected_font(hdc);
        SelectObject(hdc, previous);
        DeleteDC(hdc);
        result?
    };

    Ok(FontDataSource::Memory {
        data,
        name: name.to_string(),
    })
}

fn extract_font_data(
    font: HFONT,
    attr: &FontAttributes,
    pixel_size: u16,
) -> anyhow::Result<ParsedFont> {
    let source = extract_raw_font_data(font, &attr.family)?;

    let mut font_info = vec![];
    parse_and_collect_font_info(&source, &mut font_info, FontOrigin::Gdi)?;
    let matches = ParsedFont::best_match(attr, pixel_size, font_info);

    match matches {
        Some(m) => Ok(m),
        None => anyhow::bail!("No font matching {:?} in {:?}", attr, source),
    }
}

/// Convert a rust string to a windows wide string
fn wide_string(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn load_font(font_attr: &FontAttributes, pixel_size: u16) -> anyhow::Result<ParsedFont> {
    let mut log_font = LOGFONTW {
        lfHeight: 0,
        lfWidth: 0,
        lfEscapement: 0,
        lfOrientation: 0,
        lfWeight: font_attr.weight.to_opentype_weight() as _,
        lfItalic: if font_attr.style != WTFontStyle::Normal {
            1
        } else {
            0
        },
        lfUnderline: 0,
        lfStrikeOut: 0,
        lfCharSet: 0,
        lfOutPrecision: OUT_TT_ONLY_PRECIS as u8,
        lfClipPrecision: 0,
        lfQuality: 0,
        lfPitchAndFamily: FIXED_PITCH as u8,
        lfFaceName: [0u16; 32],
    };

    let name = wide_string(&font_attr.family);
    if name.len() > LF_FACESIZE {
        anyhow::bail!(
            "family name {:?} is too large for LOGFONTW",
            font_attr.family
        );
    }
    for (i, &c) in name.iter().enumerate() {
        log_font.lfFaceName[i] = c;
    }

    unsafe {
        let font = CreateFontIndirectW(&log_font);
        let result = extract_font_data(font, font_attr, pixel_size);
        DeleteObject(font as *mut _);
        result
    }
}

pub fn parse_log_font(log_font: &LOGFONTW, hdc: HDC) -> anyhow::Result<(ParsedFont, f64)> {
    let name = String::from_utf16(&log_font.lfFaceName)?;
    unsafe {
        let font = CreateFontIndirectW(log_font);
        let source = extract_raw_font_data(font, &name);
        DeleteObject(font as *mut _);
        let source = source?;

        let point_size = MulDiv(-log_font.lfHeight, 72, GetDeviceCaps(hdc, LOGPIXELSY)) as f64;
        let pixel_size = log_font.lfHeight.abs() as u16;

        let mut attr = FontAttributes::new(&name);
        attr.weight = config::FontWeight::from_opentype_weight(log_font.lfWeight as u16);
        if log_font.lfItalic == 1 {
            attr.style = WTFontStyle::Italic;
        }

        let mut font_info = vec![];
        parse_and_collect_font_info(&source, &mut font_info, FontOrigin::Gdi)?;
        let matches = ParsedFont::best_match(&attr, pixel_size, font_info);

        match matches {
            Some(m) => Ok((m, point_size)),
            None => anyhow::bail!("No font matching {:?} in {:?}", attr, source),
        }
    }
}

fn attributes_to_descriptor(font_attr: &FontAttributes) -> FontDescriptor {
    FontDescriptor {
        family_name: font_attr.family.to_string(),
        weight: FontWeight::from_u32(font_attr.weight.to_opentype_weight() as u32),
        stretch: FontStretch::Normal,
        style: match font_attr.style {
            WTFontStyle::Italic => FontStyle::Italic,
            WTFontStyle::Oblique => FontStyle::Oblique,
            WTFontStyle::Normal => FontStyle::Normal,
        },
    }
}

fn handle_from_descriptor(
    attr: &FontAttributes,
    collection: &dwrote::FontCollection,
    descriptor: &FontDescriptor,
    pixel_size: u16,
) -> Option<ParsedFont> {
    let font = collection.get_font_from_descriptor(&descriptor)?;
    let face = font.create_font_face();
    for file in face.get_files() {
        if let Some(path) = file.get_font_file_path() {
            let family_name = font.family_name();

            log::debug!("{} -> {}", family_name, path.display());
            let source = FontDataSource::OnDisk(path);
            match best_matching_font(&source, attr, FontOrigin::DirectWrite, pixel_size) {
                Ok(Some(parsed)) => {
                    return Some(parsed);
                }
                Ok(None) => {}
                Err(err) => log::warn!("While parsing: {:?}: {:#}", source, err),
            }
        }
    }
    None
}

impl FontLocator for GdiFontLocator {
    fn load_fonts(
        &self,
        fonts_selection: &[FontAttributes],
        loaded: &mut HashSet<FontAttributes>,
        pixel_size: u16,
    ) -> anyhow::Result<Vec<ParsedFont>> {
        let mut fonts = Vec::new();
        let collection = dwrote::FontCollection::system();

        for font_attr in fonts_selection {
            let descriptor = attributes_to_descriptor(font_attr);

            fn try_handle(
                font_attr: &FontAttributes,
                parsed: ParsedFont,
                fonts: &mut Vec<ParsedFont>,
                loaded: &mut HashSet<FontAttributes>,
            ) -> bool {
                if parsed.matches_name(font_attr) {
                    fonts.push(parsed);
                    loaded.insert(font_attr.clone());
                    true
                } else {
                    log::debug!("parsed {:?} doesn't match {:?}", parsed, font_attr);
                    false
                }
            }

            match handle_from_descriptor(font_attr, &collection, &descriptor, pixel_size) {
                Some(handle) => {
                    log::debug!("Got {:?} from dwrote", handle);
                    if try_handle(font_attr, handle, &mut fonts, loaded) {
                        continue;
                    }
                }
                None => {
                    log::debug!("dwrote couldn't resolve {:?}", font_attr);
                }
            }

            match load_font(font_attr, pixel_size) {
                Ok(handle) => {
                    log::debug!("Got {:?} from gdi", handle);
                    try_handle(font_attr, handle, &mut fonts, loaded);
                }
                Err(err) => {
                    log::debug!("gdi couldn't resolve {:?} to a path: {:#}", font_attr, err);
                }
            }
        }

        Ok(fonts)
    }

    fn locate_fallback_for_codepoints(
        &self,
        codepoints: &[char],
    ) -> anyhow::Result<Vec<ParsedFont>> {
        let text: Vec<u16> = codepoints
            .iter()
            .map(|&c| c as u16)
            .chain(std::iter::once(0))
            .collect();

        let collection = dwrote::FontCollection::system();
        struct Source {
            locale: String,
            len: u32,
        }
        impl dwrote::TextAnalysisSourceMethods for Source {
            fn get_locale_name<'a>(&'a self, _: u32) -> (Cow<'a, str>, u32) {
                (Cow::Borrowed(&self.locale), self.len)
            }
            fn get_paragraph_reading_direction(&self) -> u32 {
                DWRITE_READING_DIRECTION_LEFT_TO_RIGHT
            }
        }

        let source = dwrote::TextAnalysisSource::from_text(
            Box::new(Source {
                locale: "".to_string(),
                len: codepoints.len() as u32,
            }),
            Cow::Borrowed(&text),
        );

        let mut handles = vec![];
        let mut resolved = HashSet::new();

        if let Some(fallback) = dwrote::FontFallback::get_system_fallback() {
            let mut start = 0usize;
            let mut len = codepoints.len();
            loop {
                let result = fallback.map_characters(
                    &source,
                    start as u32,
                    len as u32,
                    &collection,
                    None,
                    FontWeight::Regular,
                    FontStyle::Normal,
                    FontStretch::Normal,
                );

                if let Some(font) = result.mapped_font {
                    log::trace!(
                        "DirectWrite Suggested fallback: {} {}",
                        font.family_name(),
                        font.face_name()
                    );

                    let attr = FontAttributes {
                        weight: WTFontWeight::from_opentype_weight(font.weight().to_u32() as _),
                        stretch: WTFontStretch::from_opentype_stretch(font.stretch().to_u32() as _),
                        style: WTFontStyle::Normal,
                        family: font.family_name(),
                        is_fallback: true,
                        is_synthetic: true,
                        harfbuzz_features: None,
                        freetype_load_target: None,
                        freetype_render_target: None,
                        freetype_load_flags: None,
                        scale: None,
                        assume_emoji_presentation: None,
                    };

                    if !resolved.contains(&attr) {
                        resolved.insert(attr.clone());

                        let descriptor = attributes_to_descriptor(&attr);
                        if let Some(handle) = handle_from_descriptor(
                            &attr,
                            &collection,
                            &descriptor,
                            16, /* pixel_size: irrelevant really as we kinda want a scalable font for fallback */
                        ) {
                            handles.push(handle);
                        }
                    }
                }
                if result.mapped_length > 0 {
                    start += result.mapped_length
                } else {
                    break;
                }
                if start == codepoints.len() {
                    break;
                }
                len = codepoints.len() - start;
            }
        } else {
            log::error!("Unable to get system fallback from dwrote");
        }

        Ok(handles)
    }

    fn enumerate_family_names(&self) -> anyhow::Result<Vec<String>> {
        Ok(dwrote::FontCollection::system()
            .families_iter()
            .filter_map(|family| family.family_name().ok())
            .collect())
    }

    fn enumerate_all_fonts(&self) -> anyhow::Result<Vec<ParsedFont>> {
        let collection = dwrote::FontCollection::system();
        let mut fonts = vec![];
        let mut files = HashSet::new();
        for family in collection.families_iter() {
            let count = family.get_font_count();
            for idx in 0..count {
                let font = family.get_font(idx);
                let face = font.create_font_face();
                for file in face.get_files() {
                    if let Some(path) = file.get_font_file_path() {
                        if files.contains(&path) {
                            continue;
                        }
                        files.insert(path.clone());

                        let source = FontDataSource::OnDisk(path);
                        if let Err(err) = parse_and_collect_font_info(
                            &source,
                            &mut fonts,
                            FontOrigin::DirectWrite,
                        ) {
                            log::warn!("While parsing: {:?}: {:#}", source, err);
                        }
                    }
                }
            }
        }
        fonts.sort();

        Ok(fonts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_bytes(pool: &LiveFonts, bytes: &[u8]) -> Arc<Box<[u8]>> {
        read_font_data(pool, bytes.len(), |offset, buf| {
            buf.copy_from_slice(&bytes[offset..offset + buf.len()]);
            true
        })
        .unwrap()
    }

    #[test]
    fn large_font_hits_check_the_last_byte_without_a_full_size_read() {
        let pool = LiveFonts::default();
        let mut bytes = vec![42; 1024 * 1024 + 1];
        let first = read_bytes(&pool, &bytes);
        let same = read_font_data(&pool, bytes.len(), |offset, buf| {
            assert!(buf.len() < bytes.len());
            buf.copy_from_slice(&bytes[offset..offset + buf.len()]);
            true
        })
        .unwrap();
        assert!(Arc::ptr_eq(&first, &same));

        *bytes.last_mut().unwrap() = 0;
        let other = read_bytes(&pool, &bytes);
        assert!(!Arc::ptr_eq(&first, &other));
        assert_eq!(&other[..], &bytes[..]);
    }

    #[test]
    fn partial_read_failure_falls_back_to_a_checked_full_read() {
        let pool = LiveFonts::default();
        let bytes = vec![17; 512 * 1024 + 3];
        let first = read_bytes(&pool, &bytes);
        let same = read_font_data(&pool, bytes.len(), |_, buf| {
            if buf.len() != bytes.len() {
                return false;
            }
            buf.copy_from_slice(&bytes);
            true
        })
        .unwrap();
        assert!(Arc::ptr_eq(&first, &same));
        assert!(read_font_data(&pool, bytes.len(), |_, _| false).is_err());
    }

    #[test]
    fn concurrent_reads_share_font_bytes_only_while_in_use() {
        let pool = LiveFonts::default();
        let barrier = std::sync::Barrier::new(2);
        let load = || {
            read_font_data(&pool, 4, |_, buf| {
                // Both readers start with an empty pool.
                barrier.wait();
                buf.copy_from_slice(&[1, 2, 3, 4]);
                true
            })
            .unwrap()
        };
        let (first, second) = std::thread::scope(|scope| {
            let other = scope.spawn(load);
            (load(), other.join().unwrap())
        });
        let weak = Arc::downgrade(&first);
        assert!(Arc::ptr_eq(&first, &second));

        drop(first);
        assert!(weak.upgrade().is_some());
        drop(second);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn same_length_and_prefix_do_not_identify_a_font() {
        let pool = LiveFonts::default();
        let first = read_bytes(&pool, &[5, 6, 7, 8]);
        let other = read_bytes(&pool, &[5, 6, 7, 9]);
        assert!(!Arc::ptr_eq(&first, &other));
        assert_eq!(&other[..], &[5, 6, 7, 9]);
    }
}
