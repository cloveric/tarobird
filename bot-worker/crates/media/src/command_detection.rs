use tb_js::re;
use tb_js::string::trim;

pub fn is_reset_command(text: &str) -> bool {
    re!(r"^\/reset(?:@\w+)?(?:\s|$)", "i").test(trim(text))
}
