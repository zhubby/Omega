//! A half-block rendering of the pixel octopus from assets/omega.svg.
use crate::screen::{Frame, MINT, SKY, VIOLET, rgb};
use crossterm::style::Color;
use std::io;

const FACE: Color = rgb(0x161539);
const ICE: Color = rgb(0x9cfff0);
const CYAN: Color = rgb(0x21dcf2);
const BLUE: Color = rgb(0x4587ff);

const MARK: [&str; 18] = [
    "      mmmmmm      ",
    "    iimmmmmmmm    ",
    "   iimffffffmmc   ",
    "   imffffffffcc   ",
    "  imffffffffffcc  ",
    "  mmffffffffffcc  ",
    "  ccfmmffffmmfcc  ",
    "  ccfmmffffmmfcb  ",
    "  ccfmmffffmmfbb  ",
    "bb ccffffffffbb bb",
    "b   bbffffffbb   b",
    "bb   bbffffbb   bb",
    " bbbbbbb  bbbbbbb ",
    "  ssssss  ssssss  ",
    " v vv vv  vv vv v ",
    " vvvv vv  vv vvvv ",
    "    v vv  vv v    ",
    "   vv vv  vv vv   ",
];

// Each pair of rows occupies a single terminal line.
const NAME: [&str; 10] = [
    "  ####   ##     ##  #######    #####     ###  ",
    " ######  ###   ###  #######   ######    ##### ",
    "##    ## #### ####  ##       ##        ##   ##",
    "##    ## ## ### ##  ##       ##        ##   ##",
    "##    ## ##  #  ##  ######   ##  ####  #######",
    "##    ## ##     ##  ######   ##  ####  #######",
    "##    ## ##     ##  ##       ##    ##  ##   ##",
    "##    ## ##     ##  ##       ##    ##  ##   ##",
    " ######  ##     ##  #######   #######  ##   ##",
    "  ####   ##     ##  #######    #####   ##   ##",
];

fn pixel(code: u8) -> Option<Color> {
    match code {
        b'i' => Some(ICE),
        b'm' => Some(MINT),
        b'c' => Some(CYAN),
        b'b' => Some(SKY),
        b's' => Some(BLUE),
        b'v' => Some(VIOLET),
        b'f' => Some(FACE),
        _ => None,
    }
}

fn logo(frame: &mut Frame, x: usize, y: usize) -> io::Result<()> {
    for (row, pair) in MARK.as_chunks::<2>().0.iter().enumerate() {
        for (col, (a, b)) in pair[0].bytes().zip(pair[1].bytes()).enumerate() {
            frame.pixel(x + col, y + row, pixel(a), pixel(b))?;
        }
    }
    Ok(())
}

fn name(frame: &mut Frame, x: usize, y: usize) -> io::Result<()> {
    let colors = [
        ICE,
        MINT,
        rgb(0x37ebed),
        CYAN,
        rgb(0x24c8fc),
        SKY,
        rgb(0x37a1ff),
        BLUE,
        rgb(0x697eff),
        VIOLET,
    ];
    for (row, pair) in NAME.as_chunks::<2>().0.iter().enumerate() {
        for (col, (a, b)) in pair[0].bytes().zip(pair[1].bytes()).enumerate() {
            frame.pixel(
                x + col,
                y + row,
                (a == b'#').then_some(colors[row * 2]),
                (b == b'#').then_some(colors[row * 2 + 1]),
            )?;
        }
    }
    Ok(())
}

pub fn welcome(frame: &mut Frame, top: usize, height: usize, workspace: bool) -> io::Result<()> {
    let w = frame.width;
    let wide = w >= 74 && height >= 9;
    let mark = height >= 9 && w >= 20;
    let h = if mark { 9 } else { 1 };
    let tips = height >= h + 3 && w >= 42;
    let y = top + height.saturating_sub(h + if tips { 3 } else { 0 }) / 2;
    if wide {
        let x = (w - (18 + 4 + NAME[0].len())) / 2;
        logo(frame, x, y)?;
        name(frame, x + 22, y + 2)?;
    } else if mark {
        logo(frame, (w - 18) / 2, y)?;
    } else if height > 0 {
        frame.center(y, MINT, "Ω  O M E G A")?;
    }
    if tips {
        let tips = if workspace {
            [
                ("@file", " attach"),
                ("/help", " commands"),
                ("/resume", " last run"),
            ]
        } else {
            [
                ("/help", " keys"),
                ("/model", " models"),
                ("/resume", " last run"),
            ]
        };
        frame.keys(y + h + 1, &tips, true)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_rows_align() {
        for rows in [&MARK[..], &NAME[..]] {
            assert!(rows.iter().all(|s| s.len() == rows[0].len()));
        }
    }
}
