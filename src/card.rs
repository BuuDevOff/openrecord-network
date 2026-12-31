//! What a source shows when there is no picture of the other computer: a card
//! with a few words, and the figures drawn over a picture.

use std::sync::{Arc, OnceLock};

use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{fontdb, Options, Tree};

const WIDTH: f32 = 1920.0;
const HEIGHT: f32 = 1080.0;
/// Characters on a line of small text.
const LINE: usize = 72;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Card {
    pub width: u32,
    pub height: u32,
    pub title: String,
    /// Written large, for a code.
    pub large: Option<String>,
    pub lines: Vec<String>,
}

struct Fonts {
    options: Options<'static>,
    family: String,
}

/// The fonts of the system, read once a card is first drawn.
fn fonts() -> &'static Fonts {
    static FONTS: OnceLock<Fonts> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut all = fontdb::Database::new();
        let windows = std::env::var("SystemRoot").unwrap_or_default();
        // One family is enough, and a system can have a thousand.
        for file in [
            format!("{windows}\\Fonts\\segoeui.ttf"),
            format!("{windows}\\Fonts\\segoeuib.ttf"),
            "/System/Library/Fonts/Helvetica.ttc".to_owned(),
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf".to_owned(),
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf".to_owned(),
        ] {
            let _ = all.load_font_file(file);
        }
        if all.is_empty() {
            all.load_system_fonts();
        }
        let first = all.faces().next().and_then(|face| face.families.first());
        let family = first.map(|(name, _)| name.clone()).unwrap_or_default();
        let options = Options {
            fontdb: Arc::new(all),
            font_family: family.clone(),
            ..Options::default()
        };
        Fonts { options, family }
    })
}

fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// `text` in lines of [`LINE`] characters at most, cut between words.
fn wrapped(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(line) if line.chars().count() + 1 + word.chars().count() <= LINE => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_owned()),
        }
    }
    lines
}

/// Two screens and the waves between them: the drawing of the plugin.
const MARK: &str = r##"<g fill="none" stroke="#a78bfa" stroke-width="12" stroke-linecap="round" stroke-linejoin="round"><rect x="0" y="0" width="120" height="84" rx="14"/><path d="M36 112h48"/><rect x="236" y="0" width="120" height="84" rx="14"/><path d="M272 112h48"/><path d="M152 42h52M184 20l22 22-22 22" stroke="#7c3aed"/></g>"##;

fn svg(card: &Card) -> String {
    let family = escaped(&fonts().family);
    let mut y = 560.0;
    let mut text = format!(
        r##"<text x="960" y="{y}" font-size="64" font-weight="700" fill="#f5f3ff">{}</text>"##,
        escaped(&card.title)
    );
    if let Some(large) = &card.large {
        y += 180.0;
        text += &format!(
            r##"<text x="960" y="{y}" font-size="150" font-weight="700" letter-spacing="8" fill="#a78bfa">{}</text>"##,
            escaped(large)
        );
        y += 20.0;
    }
    y += 34.0;
    for line in card.lines.iter().flat_map(|line| wrapped(line)) {
        y += 52.0;
        text += &format!(
            r##"<text x="960" y="{y}" font-size="38" fill="#a1a1aa">{}</text>"##,
            escaped(&line)
        );
    }
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {WIDTH} {HEIGHT}" width="{WIDTH}" height="{HEIGHT}"><g transform="translate(782 300)">{MARK}</g><g font-family="{family}" text-anchor="middle">{text}</g></svg>"##
    )
}

fn painted(svg: &str, pixmap: &mut Pixmap, transform: Transform) {
    if let Ok(tree) = Tree::from_str(svg, &fonts().options) {
        resvg::render(&tree, transform, &mut pixmap.as_mut());
    }
}

/// The card as red, green, blue and opaque. Nothing for a size of nothing.
pub fn draw(card: &Card) -> Option<Vec<u8>> {
    let mut pixmap = Pixmap::new(card.width, card.height)?;
    pixmap.fill(resvg::tiny_skia::Color::from_rgba8(0x0c, 0x0a, 0x14, 255));
    let (width, height) = (card.width as f32, card.height as f32);
    let scale = (width / WIDTH).min(height / HEIGHT);
    let left = (width - WIDTH * scale) / 2.0;
    let top = (height - HEIGHT * scale) / 2.0;
    let place = Transform::from_row(scale, 0.0, 0.0, scale, left, top);
    painted(&svg(card), &mut pixmap, place);
    Some(pixmap.take())
}

/// A line of figures, drawn once and laid over the pictures until it changes.
pub struct Figures {
    text: String,
    height: u32,
    pixmap: Pixmap,
}

impl Figures {
    /// For a picture `height` high.
    pub fn new(text: String, height: u32) -> Option<Self> {
        let size = (height as f32 / 36.0).max(12.0);
        // Room for the widest letters; the width drawn is measured below.
        let wide = (text.chars().count() as f32 * size * 0.54 + size * 2.0) as u32;
        let mut pixmap = Pixmap::new(wide, (size * 1.9) as u32)?;
        pixmap.fill(resvg::tiny_skia::Color::from_rgba8(12, 10, 20, 200));
        let family = escaped(&fonts().family);
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{wide}" height="{}"><text x="{size}" y="{}" font-family="{family}" font-size="{size}" fill="#f5f3ff">{}</text></svg>"##,
            size * 1.9,
            size * 1.3,
            escaped(&text)
        );
        painted(&svg, &mut pixmap, Transform::default());
        Some(Self {
            text,
            height,
            pixmap,
        })
    }

    pub fn fits(&self, height: u32) -> bool {
        self.height == height
    }

    pub fn is(&self, text: &str, height: u32) -> bool {
        self.text == text && self.height == height
    }

    /// Lay it over an opaque picture `width` wide, at the top left.
    pub fn over(&self, rgba: &mut [u8], width: u32) {
        let (row, own) = (width as usize * 4, self.pixmap.width() as usize * 4);
        let margin = self.pixmap.height() as usize / 2;
        let (left, shown) = (margin * 4, own.min(row.saturating_sub(margin * 8)));
        let lines = self.pixmap.data().chunks_exact(own);
        for (to, from) in rgba.chunks_exact_mut(row).skip(margin).zip(lines) {
            let to = to.get_mut(left..left + shown).unwrap_or_default();
            for (to, from) in to
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(from.as_chunks::<4>().0)
            {
                let through = 255 - u32::from(from[3]);
                for (to, from) in to.iter_mut().zip(from).take(3) {
                    *to = (u32::from(*from) + u32::from(*to) * through / 255).min(255) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_is_drawn_at_any_size_with_any_text() {
        for (width, height) in [(1920, 1080), (1080, 1920), (16, 16)] {
            let card = Card {
                width,
                height,
                title: "<b>&\"\u{1}Émile</b>".into(),
                large: Some("1234 5678".into()),
                lines: vec!["word ".repeat(60), "x".repeat(400)],
            };
            let drawn = draw(&card).unwrap();
            assert_eq!(drawn.len(), (width * height * 4) as usize);
            assert!(drawn.iter().skip(3).step_by(4).all(|alpha| *alpha == 255));
        }
        assert!(draw(&Card::default()).is_none());
    }

    #[test]
    fn the_text_is_there() {
        let card = |title: &str| Card {
            width: 960,
            height: 540,
            title: title.into(),
            ..Card::default()
        };
        assert_ne!(draw(&card("")), draw(&card("Connected")));
        assert_eq!(wrapped(&"word ".repeat(30)).len(), 3);
    }

    #[test]
    fn figures_stay_inside_the_picture() {
        for (width, height) in [(1920, 1080), (64, 64), (2, 900)] {
            let mut picture = vec![255; width * height * 4];
            let figures = Figures::new("120 ms, 12.5 Mb/s".into(), height as u32).unwrap();
            figures.over(&mut picture, width as u32);
            assert!(picture.iter().skip(3).step_by(4).all(|alpha| *alpha == 255));
        }
    }
}
