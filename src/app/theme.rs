//! Colors.

use super::draw::Color;

pub struct Theme {
    pub back: Color,
    /// Cards on the background.
    pub card: Color,
    /// Buttons and fields on a card.
    pub raised: Color,
    pub line: Color,
    pub text: Color,
    pub dim: Color,
    pub faint: Color,
    /// The one button that matters, and the text on it.
    pub strong: Color,
    pub on_strong: Color,
    pub danger: Color,
    pub good: Color,
}

/// Real black, so the pixels of an OLED screen stay off. The island always looks like this.
pub static AMOLED: Theme = Theme {
    back: Color::hex(0x00_0000),
    card: Color::hex(0x0c_0c0d),
    raised: Color::hex(0x1c_1c1f),
    line: Color::hex(0xff_ffff).alpha(0.09),
    text: Color::hex(0xff_ffff),
    dim: Color::hex(0xa1_a1a8),
    faint: Color::hex(0x6c_6c74),
    strong: Color::hex(0xff_ffff),
    on_strong: Color::hex(0x00_0000),
    danger: Color::hex(0xff_453a),
    good: Color::hex(0x32_d74b),
};

pub static LIGHT: Theme = Theme {
    back: Color::hex(0xf4_f4f6),
    card: Color::hex(0xff_ffff),
    raised: Color::hex(0xe9_e9ed),
    line: Color::hex(0x00_0000).alpha(0.08),
    text: Color::hex(0x0b_0b0d),
    dim: Color::hex(0x5c_5c64),
    faint: Color::hex(0x8a_8a92),
    strong: Color::hex(0x0b_0b0d),
    on_strong: Color::hex(0xff_ffff),
    danger: Color::hex(0xd7_1f16),
    good: Color::hex(0x14_8a2b),
};
