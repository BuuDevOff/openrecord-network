//! A decoded picture, and its colours as OpenRecord wants them.

/// A picture in NV12: a byte of light for each pixel, then two of colour for
/// each four.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub pts_us: i64,
    pub width: u32,
    pub height: u32,
    pub nv12: Vec<u8>,
    /// BT.601 rather than BT.709.
    pub bt601: bool,
    /// 0 to 255 rather than 16 to 235.
    pub full: bool,
}

/// How many bytes a picture of this size has. Odd sizes round up.
pub fn bytes(width: u32, height: u32) -> usize {
    let (width, height) = (width as usize, height as usize);
    width * height + width.next_multiple_of(2) * height.div_ceil(2)
}

const SHIFT: i32 = 14;

/// The factors of a matrix, in fixed point.
struct Factors {
    light: i32,
    black: i32,
    red_v: i32,
    green_u: i32,
    green_v: i32,
    blue_u: i32,
}

impl Factors {
    fn of(picture: &Picture) -> Self {
        let (kr, kb) = if picture.bt601 {
            (0.299, 0.114)
        } else {
            (0.2126, 0.0722)
        };
        let kg = 1.0 - kr - kb;
        let (light, colour) = if picture.full {
            (1.0, 1.0)
        } else {
            (255.0 / 219.0, 255.0 / 224.0)
        };
        let fixed = |value: f64| (value * f64::from(1 << SHIFT)).round() as i32;
        Self {
            light: fixed(light),
            black: if picture.full { 0 } else { 16 },
            red_v: fixed(2.0 * (1.0 - kr) * colour),
            green_u: fixed(2.0 * (1.0 - kb) * kb / kg * colour),
            green_v: fixed(2.0 * (1.0 - kr) * kr / kg * colour),
            blue_u: fixed(2.0 * (1.0 - kb) * colour),
        }
    }
}

/// Write `picture` as red, green, blue and opaque into `out`, which takes its
/// size.
pub fn to_rgba(picture: &Picture, out: &mut Vec<u8>) {
    let (width, height) = (picture.width as usize, picture.height as usize);
    out.resize(width * height * 4, 0);
    if picture.nv12.len() < bytes(picture.width, picture.height) || width == 0 {
        out.fill(0);
        return;
    }
    let factors = Factors::of(picture);
    let (light, colour) = picture.nv12.split_at(width * height);
    let wide = width.next_multiple_of(2);
    let rows = out
        .chunks_exact_mut(width * 4)
        .zip(light.chunks_exact(width));
    for (row, (out, light)) in rows.enumerate() {
        let colour = &colour[row / 2 * wide..][..wide];
        let pairs = out.chunks_mut(8).zip(light.chunks(2));
        for ((out, light), uv) in pairs.zip(colour.as_chunks::<2>().0) {
            let (u, v) = (i32::from(uv[0]) - 128, i32::from(uv[1]) - 128);
            let red = factors.red_v * v;
            let green = -factors.green_u * u - factors.green_v * v;
            let blue = factors.blue_u * u;
            for (pixel, light) in out.as_chunks_mut::<4>().0.iter_mut().zip(light) {
                let light = (i32::from(*light) - factors.black) * factors.light;
                let byte = |colour: i32| {
                    ((light + colour + (1 << (SHIFT - 1))) >> SHIFT).clamp(0, 255) as u8
                };
                *pixel = [byte(red), byte(green), byte(blue), 255];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(light: u8, u: u8, v: u8, bt601: bool, full: bool) -> [u8; 4] {
        let (width, height) = (5, 3);
        let mut nv12 = vec![light; 15];
        nv12.extend([u, v].repeat(6));
        assert_eq!(nv12.len(), bytes(width, height));
        let picture = Picture {
            pts_us: 0,
            width,
            height,
            nv12,
            bt601,
            full,
        };
        let mut out = Vec::new();
        to_rgba(&picture, &mut out);
        assert_eq!(out.len(), 60);
        let first = *out.first_chunk().unwrap();
        assert!(out.as_chunks::<4>().0.iter().all(|pixel| *pixel == first));
        first
    }

    #[test]
    fn colours_are_the_ones_of_the_standards() {
        assert_eq!(flat(16, 128, 128, false, false), [0, 0, 0, 255]);
        assert_eq!(flat(235, 128, 128, false, false), [255; 4]);
        assert_eq!(flat(255, 128, 128, false, true), [255; 4]);
        // Pure red: BT.709 then BT.601, 16 to 235.
        for (yuv, bt601) in [([63, 102, 240], false), ([81, 90, 240], true)] {
            let [red, green, blue, _] = flat(yuv[0], yuv[1], yuv[2], bt601, false);
            assert!(
                red >= 252 && green <= 3 && blue <= 3,
                "{red} {green} {blue}"
            );
        }
    }
}
