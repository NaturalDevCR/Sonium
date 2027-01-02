//! "Now playing" information of a stream, published through the control API.

use chrono::{DateTime, SubsecRound, Utc};
use serde::{Deserialize, Serialize};

const MAX_TEXT_CHARS: usize = 512;
const MAX_URL_BYTES: usize = 2048;

/// What a stream is playing, as shown by the web UI and other integrations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artwork_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Playback position at `position_updated_at`; it advances while playing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_updated_at: Option<DateTime<Utc>>,
}

/// Body of `PUT /streams/{id}/metadata`. It replaces everything known before.
#[derive(Debug, Default, Deserialize)]
pub struct MetadataUpdate {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    artist: Option<String>,
    #[serde(default)]
    album: Option<String>,
    #[serde(default)]
    artwork_url: Option<String>,
    #[serde(default)]
    duration_ms: Option<u64>,
    #[serde(default)]
    position_ms: Option<u64>,
}

impl MetadataUpdate {
    /// `Ok(None)` when nothing worth showing was sent, which clears the stream.
    pub fn validate(self, now: DateTime<Utc>) -> Result<Option<StreamMetadata>, String> {
        let title = text("title", self.title)?;
        let artist = text("artist", self.artist)?;
        let album = text("album", self.album)?;
        let artwork_url = self
            .artwork_url
            .map(|url| url.trim().to_owned())
            .filter(|url| !url.is_empty());
        if let Some(url) = &artwork_url {
            if url.len() > MAX_URL_BYTES {
                return Err(format!(
                    "artwork_url must be at most {MAX_URL_BYTES} bytes long"
                ));
            }
            let scheme = url.split_once("://").map(|(scheme, _)| scheme);
            if !scheme
                .is_some_and(|s| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
            {
                return Err("artwork_url must be an http:// or https:// URL".into());
            }
        }
        if title.is_none() && artist.is_none() && album.is_none() && artwork_url.is_none() {
            return Ok(None);
        }

        // Players report a position slightly past the end while they finish.
        let position_ms = match (self.position_ms, self.duration_ms) {
            (Some(position), Some(duration)) => Some(position.min(duration)),
            (position, _) => position,
        };
        Ok(Some(StreamMetadata {
            title,
            artist,
            album,
            artwork_url,
            duration_ms: self.duration_ms,
            position_ms,
            position_updated_at: position_ms.map(|_| now.trunc_subsecs(3)),
        }))
    }
}

fn text(field: &str, value: Option<String>) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value.trim();
    if value.chars().count() > MAX_TEXT_CHARS {
        return Err(format!(
            "{field} must be at most {MAX_TEXT_CHARS} characters long"
        ));
    }
    Ok((!value.is_empty()).then(|| value.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(json: serde_json::Value) -> Option<StreamMetadata> {
        serde_json::from_value::<MetadataUpdate>(json)
            .unwrap()
            .validate(Utc::now())
            .unwrap()
    }

    #[test]
    fn blank_fields_count_as_missing() {
        let metadata = validate(serde_json::json!({"title": "Song", "artist": "  ", "album": ""}));
        let metadata = metadata.expect("a title is enough");
        assert_eq!((metadata.artist, metadata.album), (None, None));
    }

    #[test]
    fn an_update_without_anything_to_show_clears_the_stream() {
        assert_eq!(validate(serde_json::json!({})), None);
        assert_eq!(
            validate(serde_json::json!({"title": " ", "position_ms": 5})),
            None
        );
    }

    #[test]
    fn position_never_exceeds_the_duration() {
        let body = serde_json::json!({"title": "Song", "duration_ms": 1000, "position_ms": 1200});
        assert_eq!(validate(body).unwrap().position_ms, Some(1000));
    }
}
