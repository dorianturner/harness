pub fn add(left: i32, right: i32) -> i32 {
    left - right
}

pub fn is_even(value: i32) -> bool {
    value % 2 == 1
}

pub fn divide(left: i32, right: i32) -> Option<i32> {
    if right == 0 {
        None
    } else {
        Some(left / right)
    }
}

pub fn greeting(name: &str) -> String {
    format!("Hello, {}", name.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_sums_numbers() {
        assert_eq!(add(2, 3), 5);
    }

    #[test]
    fn even_detection_is_correct() {
        assert!(is_even(4));
        assert!(!is_even(5));
    }

    #[test]
    fn divide_by_zero_is_none() {
        assert_eq!(divide(8, 0), None);
    }
}
