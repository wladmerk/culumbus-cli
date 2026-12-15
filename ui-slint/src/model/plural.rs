//! Russian plural forms: picks the word form that matches a count.

/// Returns `one` for 1, 21, 31... (but not 11), `few` for 2-4, 22-24... (but not 12-14),
/// and `many` for everything else, including 0 and the teens.
pub fn plural_ru(n: i64, one: &str, few: &str, many: &str) -> String {
    let m10 = n.rem_euclid(10);
    let m100 = n.rem_euclid(100);
    let form = if m10 == 1 && m100 != 11 {
        one
    } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
        few
    } else {
        many
    };
    form.to_string()
}

#[cfg(test)]
mod tests {
    use super::plural_ru;

    fn p(n: i64) -> String {
        plural_ru(n, "один", "два", "много")
    }

    #[test]
    fn picks_form_by_count() {
        assert_eq!(p(1), "один");
        assert_eq!(p(2), "два");
        assert_eq!(p(3), "два");
        assert_eq!(p(4), "два");
        for n in [5, 11, 12, 14, 20, 0, 111] {
            assert_eq!(p(n), "много", "n = {n}");
        }
        assert_eq!(p(21), "один");
        assert_eq!(p(22), "два");
    }
}
