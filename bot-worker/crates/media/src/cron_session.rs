use tb_js::{hash, time};

/// Every engine adapter recognises `tarobot-` as the mark of a session that
/// starts fresh instead of resuming this made-up id.
pub fn create_fresh_cron_session_id(job_id: &str) -> String {
    format!("tarobot-cron-{job_id}-{}-{}", base36(time::now_ms().unsigned_abs()), random36())
}

const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

fn base36(mut value: u64) -> String {
    let mut digits = Vec::new();
    loop {
        digits.push(char::from(DIGITS[(value % 36) as usize]));
        value /= 36;
        if value == 0 {
            return digits.iter().rev().collect();
        }
    }
}

/// `Math.random().toString(36).slice(2, 8)`
fn random36() -> String {
    let mut fraction = hash::random();
    std::iter::repeat_with(|| {
        fraction *= 36.0;
        let digit = fraction as usize % 36;
        fraction = fraction.fract();
        char::from(DIGITS[digit])
    })
    .take(6)
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_a_fresh_session() {
        assert_eq!((base36(0).as_str(), base36(35).as_str(), base36(36).as_str(), base36(1_679_615).as_str()), ("0", "z", "10", "zzzz"));
        let id = create_fresh_cron_session_id("0a1b2c3d");
        assert!(tb_js::re!(r"^tarobot-cron-0a1b2c3d-[a-z0-9]{8}-[a-z0-9]{6}$").test(&id), "{id}");
        assert_ne!(id, create_fresh_cron_session_id("0a1b2c3d"));
    }
}
