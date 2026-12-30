//! The flower of SEMPER, from cyan at the top left to violet at the bottom right.

use super::screen::{Ink, Line, PLAIN};

/// Each letter is two columns of four points.
const FLOWER: [&str; 8] = [
    "    ⢀⣴⣾⣿⣿⣷⣦⡀",
    "   ⢀⣿⣿⣿⣿⡿⠛⢋⣉⡀",
    "⢀⣴⣇⠸⣿⣿⠟⠋ ⠻⣿⣿⣿⣿⣦⡀",
    "⣾⣿⣿⣄⠛⠁    ⠈⢿⣿⣿⣿⣷",
    "⢿⣿⣿⣿⣷⡀    ⢀⣤⠙⣿⣿⡿",
    "⠈⠻⣿⣿⣿⣿⣦ ⣠⣴⣿⣿⡆⢹⠟⠁",
    "   ⠈⣉⣡⣤⣾⣿⣿⣿⣿⠁",
    "    ⠈⠻⢿⣿⣿⡿⠟⠁",
];
const COLUMNS: usize = 16;
/// The last shade: that of the bottom right.
const LAST: usize = COLUMNS - 1 + 2 * (FLOWER.len() - 1);

/// All as wide, to write beside.
pub fn rows() -> Vec<Line> {
    let row = |(down, row): (usize, &&str)| {
        let letters = row.chars().enumerate().map(|(across, letter)| match letter {
            ' ' => (PLAIN, " ".to_string()),
            // A letter is twice as high as it is wide.
            _ => (PLAIN.ink(Ink::Shade((across + 2 * down) as u8)), letter.to_string()),
        });
        let mut line: Line = letters.collect();
        line.push((PLAIN, " ".repeat(COLUMNS - line.len())));
        line
    };
    FLOWER.iter().enumerate().map(row).collect()
}

/// The red, green and blue of a shade. Darker on a light ground, to be seen.
pub fn colour(shade: u8, light: bool) -> [u8; 3] {
    let [first, middle, last]: [[u8; 3]; 3] = match light {
        false => [[94, 234, 232], [56, 152, 255], [120, 104, 255]],
        true => [[0, 138, 150], [20, 95, 210], [88, 60, 200]],
    };
    let part = 2.0 * f32::from(shade) / LAST as f32;
    let (from, to, part) =
        if part < 1.0 { (first, middle, part) } else { (middle, last, part.min(2.0) - 1.0) };
    let mix = |at: usize| {
        let (from, to) = (f32::from(from[at]), f32::from(to[at]));
        (from + (to - from) * part).round() as u8
    };
    [mix(0), mix(1), mix(2)]
}

#[cfg(test)]
mod tests {
    use super::super::screen::length;
    use super::*;

    #[test]
    fn the_flower_goes_from_one_colour_to_another() {
        let rows = rows();
        assert_eq!(rows.len(), 8);
        assert!(rows.iter().all(|row| length(row) == COLUMNS), "{rows:?}");
        assert_eq!(colour(0, false), [94, 234, 232]);
        assert_eq!(colour(LAST as u8, false), [120, 104, 255]);
        for light in [false, true] {
            let all: Vec<_> = (0..=LAST as u8).map(|shade| colour(shade, light)).collect();
            assert!(all.windows(2).all(|two| two[0] != two[1]), "{all:?}");
            // Seen on its ground.
            let bright = |c: &[u8; 3]| c.iter().map(|it| u32::from(*it)).sum::<u32>();
            assert!(all.iter().all(|it| (bright(it) < 384) == light), "{all:?}");
        }
        // Half a turn gives the same flower.
        let points = |line: &Line| line.iter().map(|(_, text)| text.trim().len()).sum::<usize>();
        let sizes: Vec<_> = rows.iter().map(points).collect();
        assert!(
            sizes.iter().zip(sizes.iter().rev()).all(|(a, b)| a.abs_diff(*b) <= 3),
            "{sizes:?}"
        );
    }
}
