//! All user-facing responses, in Persian.
//!
//! Kept in one place so wording changes never touch handler logic.

pub const DOWNLOADING: &str = "در حال دانلود…";
pub const ERROR: &str = "خطا در دانلود";
pub const TOO_LONG: &str = "تایم و حجم این ویدیو بیش از حد مجاز است.";
pub const UNSUPPORTED: &str = "این ویدیو پشتیبانی نمی‌شود.";
pub const PHOTO_UNSUPPORTED: &str = "این پست عکس است و فعلاً پشتیبانی نمی‌شود.";
pub const TOO_LARGE: &str = "حجم ویدیو بعد فشرده‌سازی هم بیش از حد مجاز است.";
pub const RATE_LIMITED: &str = "تعداد درخواست‌ها بیش از حد مجاز است.";
pub const QUEUE_ERROR: &str = "ثبت درخواست ناموفق بود:(";
pub const SERVICE_UNAVAILABLE: &str = "این سرویس موقتاً در دسترس نیست :|";
pub const ADMIN_COOKIE_WARNING: &str = "کوکی بگا رفته:|";
pub const QUALITY_PROMPT: &str = "کیفیت رو انتخاب کن:";
pub const AUDIO_SELECTED: &str = "فقط آهنگ انتخاب شد، در حال دانلود…";
pub const QUALITY_EXPIRED: &str = "این انتخاب منقضی شده، لینک رو دوباره بفرست.";
pub const QUALITY_NOT_YOURS: &str = "فقط فرستنده لینک می‌تونه کیفیت رو انتخاب کنه.";
pub const QUALITY_INVALID: &str = "کیفیت نامعتبره.";
pub const COMPRESS_USAGE: &str =
    "برای فشرده‌سازی، /compress را به ویدیو ریپلای کن یا به‌عنوان کپشن ویدیو بفرست.";
pub const COMPRESS_QUEUED: &str = "ویدیو برای فشرده‌سازی ثبت شد…";
pub const COMPRESS_LIMIT: &str = "این فایل از محدودیت ارسال تلگرام بزرگ‌تر است. برای حفظ کامل کیفیت و وضوح، نسخه کوچک‌ترِ افت‌دار ساخته نمی‌شود؛ Local Bot API را بررسی کن یا فایل کوچک‌تری بفرست.";
pub const COMPRESS_DOWNLOAD_LIMIT: &str = "تلگرام نتوانست فایل را دانلود کند. برای فایل‌های بزرگ‌تر از ۲۰ مگابایت، مطمئن شو LOCAL_BOT_API_URL در هر دو کانتینر bot و worker تنظیم شده و Local Bot API فعال است.";

// Group settings handlers.
pub const ADMIN_ONLY: &str = "فقط مدیران گروه می‌توانند این تنظیم را تغییر دهند.";
pub const COMMAND_NOT_FOUND: &str = "کامند یافت نشد!";
pub const ENABLED_REPLY: &str = "ربات با توکل به خدا فعال شد.";
pub const DISABLED_REPLY: &str = "ربات در این گروه غیرفعال شد.";
pub const ENABLED_STATE: &str = "فعال";
pub const DISABLED_STATE: &str = "غیرفعال";

/// «کیفیت {height}p انتخاب شد، در حال دانلود…»
pub fn quality_selected(height: u32) -> String {
    format!("کیفیت {height}p انتخاب شد، در حال دانلود…")
}

/// «وضعیت ربات: {state}»
pub fn bot_state(state: &str) -> String {
    format!("وضعیت ربات: {state}")
}

/// «وضعیت: {state}\nحداکثر مدت: {duration} ثانیه»
pub fn group_status(state: &str, duration: i64) -> String {
    format!("وضعیت: {state}\nحداکثر مدت: {duration} ثانیه")
}

/// «مدت باید بین ۳۰ و {max} ثانیه باشد.»
pub fn duration_range(max: i64) -> String {
    format!("مدت باید بین ۳۰ و {max} ثانیه باشد.")
}

/// «حداکثر مدت روی {seconds} ثانیه تنظیم شد.»
pub fn duration_set(seconds: i64) -> String {
    format!("حداکثر مدت روی {seconds} ثانیه تنظیم شد.")
}
