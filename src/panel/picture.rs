/// Packs a picture for the page: at 60 a second, the four bytes per pixel the
/// emulator uses would be 70 MB/s for a card that only has black and white.
///
/// ```text
/// 'V', bits per pixel (1, 8 or 24), u16 width, u16 height, u16 colours,
/// 3 bytes per colour, pixels - 1 bit ones padded to a byte on every line
/// ```
pub fn encode(payload: &[u8]) -> Option<Vec<u8>> {
    let (size, pixels) = payload.split_at_checked(4)?;
    let width = u16::from_le_bytes([size[0], size[1]]);
    let height = u16::from_le_bytes([size[2], size[3]]);
    let count = usize::from(width) * usize::from(height);
    if count == 0 || pixels.len() != count * 4 {
        return None;
    }

    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut indexed = Vec::with_capacity(count);
    // Neighbours are mostly the same colour.
    let mut last: Option<([u8; 3], u8)> = None;
    for pixel in pixels.as_chunks::<4>().0 {
        // 0xAARRGGBB in memory order.
        let colour = [pixel[2], pixel[1], pixel[0]];
        let index = match last {
            Some((seen, index)) if seen == colour => index,
            _ => match palette.iter().position(|known| *known == colour) {
                Some(index) => index as u8,
                None if palette.len() < 256 => {
                    palette.push(colour);
                    (palette.len() - 1) as u8
                }
                None => return Some(encode_true_colour(width, height, pixels)),
            },
        };
        last = Some((colour, index));
        indexed.push(index);
    }

    let bits = if palette.len() <= 2 { 1 } else { 8 };
    let mut out = picture_header(bits, width, height, palette.len() as u16);
    out.extend(palette.iter().flatten());
    if bits == 8 {
        out.extend_from_slice(&indexed);
    } else {
        for line in indexed.chunks_exact(usize::from(width)) {
            out.extend(line.chunks(8).map(|byte| {
                byte.iter()
                    .enumerate()
                    .fold(0, |packed, (bit, index)| packed | (index << (7 - bit)))
            }));
        }
    }
    Some(out)
}

fn encode_true_colour(width: u16, height: u16, pixels: &[u8]) -> Vec<u8> {
    let mut out = picture_header(24, width, height, 0);
    for pixel in pixels.as_chunks::<4>().0 {
        out.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
    }
    out
}

fn picture_header(bits: u8, width: u16, height: u16, colours: u16) -> Vec<u8> {
    let mut out = vec![b'V', bits];
    for value in [width, height, colours] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: u16, height: u16, colours: &[u32]) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&width.to_le_bytes());
        payload.extend_from_slice(&height.to_le_bytes());
        for colour in colours {
            payload.extend_from_slice(&colour.to_le_bytes());
        }
        payload
    }

    #[test]
    fn a_black_and_white_picture_takes_a_bit_a_pixel() {
        let (black, white) = (0xff00_0000, 0xffff_ffff);
        let mut line = vec![black; 10];
        line[1] = white;
        line[9] = white;
        let encoded = encode(&picture(10, 1, &line)).unwrap();
        assert_eq!(encoded[..8], [b'V', 1, 10, 0, 1, 0, 2, 0]);
        assert_eq!(encoded[8..14], [0, 0, 0, 255, 255, 255]);
        assert_eq!(encoded[14..], [0b0100_0000, 0b0100_0000]);
    }

    #[test]
    fn colours_keep_their_order_and_their_channels() {
        let encoded = encode(&picture(3, 1, &[0xff11_2233, 0xff44_5566, 0xff77_8899])).unwrap();
        assert_eq!(encoded[..8], [b'V', 8, 3, 0, 1, 0, 3, 0]);
        assert_eq!(
            encoded[8..17],
            [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99]
        );
        assert_eq!(encoded[17..], [0, 1, 2]);
    }

    #[test]
    fn more_than_a_palette_of_colours_is_sent_as_it_is() {
        let colours: Vec<u32> = (0..300).collect();
        let encoded = encode(&picture(300, 1, &colours)).unwrap();
        assert_eq!(encoded[1], 24);
        assert_eq!(encoded.len(), 8 + 300 * 3);
    }

    #[test]
    fn a_picture_of_the_wrong_size_is_not_sent() {
        assert!(encode(&picture(2, 2, &[0, 0, 0])).is_none());
        assert!(encode(&[1, 0]).is_none());
    }
}
