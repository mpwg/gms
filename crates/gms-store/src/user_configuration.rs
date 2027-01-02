// SPDX-License-Identifier: AGPL-3.0-or-later

//! Per-account playback and library presentation preferences.

use serde::{Deserialize, Serialize, Serializer};
use sqlx::{PgConnection, types::Json};
use uuid::Uuid;

use crate::accounts::AccountError;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub enum SubtitleMode {
    #[default]
    Default,
    Always,
    OnlyForced,
    None,
    Smart,
}

impl TryFrom<String> for SubtitleMode {
    type Error = &'static str;

    fn try_from(mut value: String) -> Result<Self, Self::Error> {
        value.make_ascii_lowercase();
        match value.as_str() {
            "default" => Ok(Self::Default),
            "always" => Ok(Self::Always),
            "onlyforced" => Ok(Self::OnlyForced),
            "none" => Ok(Self::None),
            "smart" => Ok(Self::Smart),
            _ => Err("invalid subtitle mode"),
        }
    }
}

fn view_ids<S: Serializer>(views: &[Uuid], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(views.iter().map(Uuid::as_simple))
}

/// A full replacement, including the defaults for all omitted properties.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Configuration {
    #[serde(
        alias = "audioLanguagePreference",
        skip_serializing_if = "Option::is_none"
    )]
    pub audio_language_preference: Option<String>,
    #[serde(alias = "playDefaultAudioTrack")]
    pub play_default_audio_track: bool,
    #[serde(alias = "subtitleLanguagePreference")]
    pub subtitle_language_preference: Option<String>,
    #[serde(alias = "displayMissingEpisodes")]
    pub display_missing_episodes: bool,
    #[serde(alias = "groupedFolders", serialize_with = "view_ids")]
    pub grouped_folders: Vec<Uuid>,
    #[serde(alias = "subtitleMode")]
    pub subtitle_mode: SubtitleMode,
    #[serde(alias = "displayCollectionsView")]
    pub display_collections_view: bool,
    #[serde(alias = "enableLocalPassword")]
    pub enable_local_password: bool,
    #[serde(alias = "orderedViews", serialize_with = "view_ids")]
    pub ordered_views: Vec<Uuid>,
    #[serde(alias = "latestItemsExcludes", serialize_with = "view_ids")]
    pub latest_items_excludes: Vec<Uuid>,
    #[serde(alias = "myMediaExcludes", serialize_with = "view_ids")]
    pub my_media_excludes: Vec<Uuid>,
    #[serde(alias = "hidePlayedInLatest")]
    pub hide_played_in_latest: bool,
    #[serde(alias = "rememberAudioSelections")]
    pub remember_audio_selections: bool,
    #[serde(alias = "rememberSubtitleSelections")]
    pub remember_subtitle_selections: bool,
    #[serde(alias = "enableNextEpisodeAutoPlay")]
    pub enable_next_episode_auto_play: bool,
    #[serde(alias = "castReceiverId", skip_serializing_if = "Option::is_none")]
    pub cast_receiver_id: Option<String>,
}

impl Default for Configuration {
    fn default() -> Self {
        Self {
            audio_language_preference: None,
            play_default_audio_track: true,
            subtitle_language_preference: Some(String::new()),
            display_missing_episodes: false,
            grouped_folders: Vec::new(),
            subtitle_mode: SubtitleMode::Default,
            display_collections_view: false,
            enable_local_password: false,
            ordered_views: Vec::new(),
            latest_items_excludes: Vec::new(),
            my_media_excludes: Vec::new(),
            hide_played_in_latest: true,
            remember_audio_selections: true,
            remember_subtitle_selections: true,
            enable_next_episode_auto_play: true,
            cast_receiver_id: None,
        }
    }
}

impl Configuration {
    pub(crate) async fn replace(
        &self,
        db: &mut PgConnection,
        user: Uuid,
    ) -> Result<(), AccountError> {
        // GMS has no separate local-network password.
        if self.enable_local_password {
            return Err(AccountError::Invalid);
        }
        for text in [
            &self.audio_language_preference,
            &self.subtitle_language_preference,
            &self.cast_receiver_id,
        ]
        .into_iter()
        .flatten()
        {
            if text.chars().count() > 256 || text.chars().any(char::is_control) {
                return Err(AccountError::Invalid);
            }
        }
        for views in [
            &self.grouped_folders,
            &self.ordered_views,
            &self.latest_items_excludes,
            &self.my_media_excludes,
        ] {
            if views.len() > 256 {
                return Err(AccountError::Invalid);
            }
        }
        sqlx::query(
            "INSERT INTO user_configuration(user_id,settings) VALUES ($1,$2)
             ON CONFLICT (user_id) DO UPDATE SET settings=excluded.settings",
        )
        .bind(user)
        .bind(Json(self))
        .execute(db)
        .await?;
        Ok(())
    }
}
