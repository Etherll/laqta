//! The tool window's fields that are more than one number, read into what the tools take. A typo is named before
//! any work starts.

/// The sizes in an icon converter's field, such as "16, 32".
pub fn icon_sizes(text: &str) -> Result<Vec<u32>, String> {
    let parse = |size: &str| size.parse().map_err(|_| format!("\"{size}\" is not a size"));
    let sizes: Vec<u32> = text.split(',').map(str::trim).filter(|size| !size.is_empty()).map(parse).collect::<Result<_, _>>()?;
    if sizes.is_empty() {
        return Err("Type at least one size, such as 16, 32, 256".to_owned());
    }
    Ok(sizes)
}

/// The image comparer's tolerance field.
pub fn tolerance(text: &str) -> Result<u8, String> {
    text.parse().map_err(|_| "Tolerance must be a whole number from 0 to 255".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bad_size_or_tolerance_is_named() {
        assert_eq!(icon_sizes("16, 32,"), Ok(vec![16, 32]));
        assert!(icon_sizes(" , ").is_err(), "a blank field is named, not sent to the codec");
        assert_eq!(icon_sizes("16, 48x48"), Err("\"48x48\" is not a size".into()));
        assert_eq!(tolerance("255"), Ok(255));
        assert!(tolerance("300").is_err_and(|e| e.contains("0 to 255")));
    }
}
