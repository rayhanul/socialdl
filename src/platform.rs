//! Detect which social-media platform a URL belongs to.

use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    YouTube,
    TikTok,
    Instagram,
    Twitter,
    Facebook,
    Reddit,
    Pinterest,
    Tumblr,
    Vimeo,
    Imgur,
    Other,
}

impl Platform {
    pub fn detect(url: &Url) -> Self {
        let host = url
            .host_str()
            .unwrap_or_default()
            .trim_start_matches("www.")
            .trim_start_matches("m.")
            .to_ascii_lowercase();

        let is = |domains: &[&str]| {
            domains
                .iter()
                .any(|d| host == *d || host.ends_with(&format!(".{d}")))
        };

        if is(&["youtube.com", "youtu.be", "youtube-nocookie.com"]) {
            Self::YouTube
        } else if is(&["tiktok.com"]) {
            Self::TikTok
        } else if is(&["instagram.com", "instagr.am"]) {
            Self::Instagram
        } else if is(&["twitter.com", "x.com", "t.co"]) {
            Self::Twitter
        } else if is(&["facebook.com", "fb.watch", "fb.com"]) {
            Self::Facebook
        } else if is(&["reddit.com", "redd.it"]) {
            Self::Reddit
        } else if is(&["pinterest.com", "pin.it"]) {
            Self::Pinterest
        } else if is(&["tumblr.com"]) {
            Self::Tumblr
        } else if is(&["vimeo.com"]) {
            Self::Vimeo
        } else if is(&["imgur.com"]) {
            Self::Imgur
        } else {
            Self::Other
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::YouTube => "YouTube",
            Self::TikTok => "TikTok",
            Self::Instagram => "Instagram",
            Self::Twitter => "X/Twitter",
            Self::Facebook => "Facebook",
            Self::Reddit => "Reddit",
            Self::Pinterest => "Pinterest",
            Self::Tumblr => "Tumblr",
            Self::Vimeo => "Vimeo",
            Self::Imgur => "Imgur",
            Self::Other => "generic site",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Platform {
        Platform::detect(&Url::parse(s).unwrap())
    }

    #[test]
    fn detects_common_platforms() {
        assert_eq!(p("https://www.youtube.com/watch?v=abc"), Platform::YouTube);
        assert_eq!(p("https://youtu.be/abc"), Platform::YouTube);
        assert_eq!(p("https://vm.tiktok.com/xyz"), Platform::TikTok);
        assert_eq!(p("https://www.instagram.com/p/abc/"), Platform::Instagram);
        assert_eq!(p("https://x.com/user/status/1"), Platform::Twitter);
        assert_eq!(p("https://m.facebook.com/watch"), Platform::Facebook);
        assert_eq!(p("https://old.reddit.com/r/pics"), Platform::Reddit);
        assert_eq!(p("https://i.imgur.com/a.jpg"), Platform::Imgur);
        assert_eq!(p("https://example.com/a.jpg"), Platform::Other);
    }

    #[test]
    fn does_not_match_lookalike_domains() {
        assert_eq!(p("https://notyoutube.com/x"), Platform::Other);
        assert_eq!(p("https://fakex.com/x"), Platform::Other);
    }
}
