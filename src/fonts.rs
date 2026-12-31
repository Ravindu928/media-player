//! Finds system fonts for subtitle letters that the built-in font lacks.

use std::collections::HashSet;
use std::process::Command;

use eframe::egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
use eframe::egui::{Context, FontData, FontFamily, FontId};

#[derive(Default)]
pub struct FallbackFonts {
    /// Letters that were looked up before, found or not.
    tried: HashSet<char>,
}

impl FallbackFonts {
    /// Loads fonts for the letters in `text` that could not be shown so far.
    pub fn cover(&mut self, ctx: &Context, text: &str) {
        for letter in text.chars() {
            if letter.is_ascii() || letter.is_whitespace() || !self.tried.insert(letter) {
                continue;
            }
            let font = FontId::proportional(20.0);
            if ctx.fonts_mut(|f| f.has_glyph(&font, letter)) {
                continue;
            }
            if let Some((path, index)) = find_font(letter)
                && let Ok(bytes) = std::fs::read(&path)
            {
                let mut data = FontData::from_owned(bytes);
                data.index = index;
                ctx.add_font(FontInsert::new(
                    &path,
                    data,
                    vec![InsertFontFamily {
                        family: FontFamily::Proportional,
                        priority: FontPriority::Lowest,
                    }],
                ));
                // The new font is ready on the next pass; look at the rest then.
                ctx.request_repaint();
                return;
            }
        }
    }
}

/// Asks fontconfig, which nearly every Linux desktop has.
fn find_font(letter: char) -> Option<(String, u32)> {
    let output = Command::new("fc-match")
        .arg("--format=%{file}\n%{index}\n%{charset}")
        .arg(format!("sans:charset={:x}", u32::from(letter)))
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let mut lines = text.lines();
    let path = lines.next()?.to_owned();
    let index = lines.next()?.parse().ok()?;
    // fc-match always names some font, even if none has the letter.
    let has_letter = lines.next()?.split_whitespace().any(|range| {
        let (low, high) = range.split_once('-').unwrap_or((range, range));
        let parse = |v| u32::from_str_radix(v, 16);
        matches!((parse(low), parse(high)), (Ok(l), Ok(h)) if (l..=h).contains(&u32::from(letter)))
    });
    has_letter.then_some((path, index))
}
