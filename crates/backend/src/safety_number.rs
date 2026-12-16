//! How a safety number is shown, as Signal Desktop's `SafetyNumberViewer`
//! shows it: twelve blocks of five digits, four to a row, what comparing
//! them means, and the verify button. The app's safety number dialog and
//! the terminal app's `/safety` read them from here.

/// The 60 digits as twelve blocks of five.
pub fn blocks(digits: &str) -> Vec<String> {
    digits.as_bytes().chunks(5).map(|chunk| String::from_utf8_lossy(chunk).into_owned()).collect()
}

/// Blocks to a row.
pub const BLOCKS_PER_ROW: usize = 4;

/// What comparing the numbers means, for someone called `name`.
pub fn explanation(name: &str) -> String {
    format!(
        "To verify end-to-end encryption with {name}, compare the numbers above with their device. They can also scan your code with their device."
    )
}

/// What shows once they're verified.
pub fn verified(name: &str) -> String {
    format!("✓ {name} is verified")
}

/// The button: "Mark as verified", or once verified "Clear verification".
pub fn toggle_label(verified: bool) -> &'static str {
    if verified { "Clear verification" } else { "Mark as verified" }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sixty_digits_are_twelve_blocks() {
        let digits: String = (0..60).map(|n| char::from(b'0' + (n % 10) as u8)).collect();
        let blocks = super::blocks(&digits);
        assert_eq!(blocks.len(), 12);
        assert_eq!(blocks[0], "01234");
        assert_eq!(blocks[11], "56789");
    }
}
