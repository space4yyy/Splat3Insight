//! Data adapter for the compact B-style overlay card.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::dashboard::CoopDefeatFacts;
use crate::history::{ArchivedBattle, BattleRecord, HistoryCache};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OverlayState {
    pub selected: Option<OverlayBattle>,
    pub recent_summary: RecentSummary,
    #[serde(default)]
    pub salmon_run: Option<SalmonRunCard>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SalmonRunCard {
    #[serde(default)]
    pub played_time: Option<String>,
    #[serde(default)]
    pub rule: Option<String>,
    pub stage: Option<String>,
    #[serde(default)]
    pub species: Option<String>,
    #[serde(default)]
    pub boss_enemy_id: Option<i64>,
    #[serde(default)]
    pub boss_progress: Option<i64>,
    #[serde(default)]
    pub boss_encounter_count: Option<usize>,
    #[serde(default)]
    pub boss_undefeated_count: Option<usize>,
    /// Salmonid defeats across the latest regular Salmon Run or Big Run rotation.
    #[serde(default)]
    pub defeat_counts: CoopDefeatFacts,
    pub gold_scale: Option<i64>,
    pub silver_scale: Option<i64>,
    pub bronze_scale: Option<i64>,
    pub defeat_enemy_count: Option<i64>,
    pub golden_egg_count: Option<i64>,
    pub power_egg_count: Option<i64>,
    pub rescued_count: Option<i64>,
    pub rescue_count: Option<i64>,
    pub clear_count: usize,
    pub failure_count: usize,
    pub grade: Option<String>,
    pub grade_point: Option<i64>,
    pub danger_rate: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OverlayBattle {
    pub id: String,
    pub played_time: Option<String>,
    pub mode: String,
    pub bankara_mode: Option<String>,
    pub rule: Option<String>,
    pub judgement: Option<String>,
    pub power: Option<f64>,
    pub power_kind: Option<String>,
    pub power_delta: Option<f64>,
    /// Set while the selected battle is placing its power.
    #[serde(default)]
    pub power_placement: Option<PowerPlacement>,
    pub weapon_name: Option<String>,
    pub weapon_image: Option<String>,
    pub kills: Option<i64>,
    pub assists: Option<i64>,
    pub deaths: Option<i64>,
    pub specials: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PowerPlacement {
    /// Unknown when the start of the current placement cannot be inferred.
    pub record: Option<PlacementRecord>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PlacementRecord {
    pub wins: u32,
    pub losses: u32,
}

impl PlacementRecord {
    fn count(&mut self, battle: &BattleRecord) {
        match battle.judgement.as_deref() {
            Some("WIN") => self.wins += 1,
            Some("LOSE" | "DEEMED_LOSE") => self.losses += 1,
            _ => {}
        }
    }

    fn placement(self) -> PowerPlacement {
        PowerPlacement {
            record: (self.wins + self.losses < PLACEMENT_BATTLES).then_some(self),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecentSummary {
    pub sample_size: usize,
    pub win: usize,
    pub lose: usize,
    pub win_rate: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayMatchCategory {
    XMatch,
    BankaraMatch,
}

impl OverlayState {
    pub fn from_history(cache: &HistoryCache) -> Self {
        Self::from_history_filtered(cache, None)
    }

    pub fn from_history_for_match_category(
        cache: &HistoryCache,
        category: OverlayMatchCategory,
    ) -> Self {
        Self::from_history_filtered(cache, Some(category))
    }

    fn from_history_filtered(cache: &HistoryCache, category: Option<OverlayMatchCategory>) -> Self {
        let mut battles: Vec<&ArchivedBattle> = cache
            .battles
            .iter()
            .filter(|item| {
                is_overlay_battle(&item.record)
                    && match category {
                        Some(OverlayMatchCategory::XMatch) => item.record.mode == "X_MATCH",
                        Some(OverlayMatchCategory::BankaraMatch) => item.record.mode == "BANKARA",
                        None => true,
                    }
            })
            .collect();
        battles.sort_by(|left, right| right.record.played_time.cmp(&left.record.played_time));

        let recent = battles.iter().take(50);
        let win = recent
            .clone()
            .filter(|item| item.record.judgement.as_deref() == Some("WIN"))
            .count();
        let lose = recent
            .filter(|item| {
                matches!(
                    item.record.judgement.as_deref(),
                    Some("LOSE") | Some("DEEMED_LOSE") | Some("EXEMPTED_LOSE")
                )
            })
            .count();
        let sample_size = win + lose;

        Self {
            selected: battles
                .first()
                .map(|item| to_overlay_battle(item, &battles[1..])),
            salmon_run: None,
            recent_summary: RecentSummary {
                sample_size,
                win,
                lose,
                win_rate: if sample_size == 0 {
                    0.0
                } else {
                    win as f64 / sample_size as f64 * 100.0
                },
            },
        }
    }
}

fn is_overlay_battle(record: &BattleRecord) -> bool {
    matches!(
        record.mode.as_str(),
        "X_MATCH" | "BANKARA" | "EVENT_MATCH" | "PRIVATE_BATTLE"
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
enum PowerTrack {
    XMatch {
        power_kind: String,
        rule: String,
    },
    AnarchyChallenge {
        power_kind: String,
        weapon_id: String,
    },
    AnarchyOpen {
        power_kind: String,
        /// Stable player ids of the teammates, to tell whether consecutive games share a group.
        #[serde(default)]
        teammate_ids: Vec<String>,
        /// A group placing its power: SplatNet reports `bankaraPower` without a power yet,
        /// while solo play reports `bankaraPower: null`.
        #[serde(default)]
        measuring: bool,
    },
    EventMatch {
        power_kind: String,
        event_id: String,
        division: String,
        group_id: String,
    },
}

const CACHED_POWER_TRACK_KEY: &str = "__s3w_overlay_power_track_v1";

pub fn archived_battle_power_track_key(
    record: &BattleRecord,
    raw: &serde_json::Value,
) -> Option<String> {
    let item = ArchivedBattle {
        record: record.clone(),
        raw: raw.clone(),
    };
    power_track(&item).and_then(|track| serde_json::to_string(&track).ok())
}

fn power_track(item: &ArchivedBattle) -> Option<PowerTrack> {
    if let Some(serialized_track) = item
        .raw
        .get(CACHED_POWER_TRACK_KEY)
        .and_then(serde_json::Value::as_str)
    {
        return serde_json::from_str(serialized_track).ok();
    }

    let record = &item.record;
    let power_kind = record.power_kind.as_ref()?.clone();
    match (record.mode.as_str(), record.bankara_mode.as_deref()) {
        ("X_MATCH", _) => item
            .raw
            .pointer("/vsRule/rule")
            .and_then(serde_json::Value::as_str)
            .or(record.rule.as_deref())
            .filter(|rule| !rule.is_empty())
            .map(|rule| PowerTrack::XMatch {
                power_kind,
                rule: rule.to_owned(),
            }),
        ("BANKARA", Some("CHALLENGE")) => {
            let players = item.raw.pointer("/myTeam/players")?.as_array()?;
            let player = players
                .iter()
                .find(|player| {
                    player.get("isMyself").and_then(serde_json::Value::as_bool) == Some(true)
                })
                .or_else(|| players.first())?;
            let weapon_id = player
                .pointer("/weapon/id")
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.is_empty())?;
            Some(PowerTrack::AnarchyChallenge {
                power_kind,
                weapon_id: weapon_id.to_owned(),
            })
        }
        ("BANKARA", Some("OPEN")) => Some(PowerTrack::AnarchyOpen {
            power_kind,
            teammate_ids: open_teammate_ids(&item.raw),
            measuring: record.power.is_none()
                && item
                    .raw
                    .pointer("/bankaraMatch/bankaraPower")
                    .is_some_and(serde_json::Value::is_object),
        }),
        ("EVENT_MATCH", _) => {
            let event_id = event_session_id(&item.raw)?;
            // SplatNet's event battles usually carry no team id. Without one the track is
            // the event alone, and the games that measure a new rating separate the runs
            // (see `to_overlay_battle`).
            let (division, group_id) = event_group_identity(&item.raw)
                .unwrap_or_else(|| ("ANY".to_owned(), String::new()));
            Some(PowerTrack::EventMatch {
                power_kind,
                event_id,
                division,
                group_id,
            })
        }
        _ => None,
    }
}

/// Anarchy Open has no usable team identity in SplatNet's data (teammates are random in
/// solo play), so its deltas are scoped to the mode and separated by rating runs.
fn mode_level_delta_track(item: &ArchivedBattle) -> Option<&'static str> {
    (item.record.mode == "BANKARA" && item.record.bankara_mode.as_deref() == Some("OPEN"))
        .then_some("BANKARA_OPEN")
}

fn same_power_delta_track(current: &ArchivedBattle, candidate: &ArchivedBattle) -> bool {
    match (
        mode_level_delta_track(current),
        mode_level_delta_track(candidate),
    ) {
        (Some(current_scope), Some(candidate_scope)) => current_scope == candidate_scope,
        (Some(_), None) | (None, Some(_)) => false,
        (None, None) => power_track(current)
            .zip(power_track(candidate))
            .is_some_and(|(current_track, candidate_track)| current_track == candidate_track),
    }
}

fn event_session_id(raw: &serde_json::Value) -> Option<String> {
    let event_id = identifier_at_any(
        raw,
        &[
            &["eventMatch", "eventId"],
            &["eventMatch", "id"],
            &["eventBattle", "eventId"],
            &["eventBattle", "id"],
            &["challenge", "eventId"],
            &["challenge", "id"],
            &["event", "eventId"],
            &["event", "id"],
            &["leagueMatch", "eventId"],
            &["leagueMatch", "id"],
            &["leagueMatch", "leagueMatchEvent", "id"],
            &["eventMatchId"],
            &["eventId"],
            &["eventBattleId"],
            &["challengeId"],
        ],
    )?;
    let time_slot = identifier_at_any(
        raw,
        &[
            &["eventMatch", "timeSlotId"],
            &["eventMatch", "scheduleId"],
            &["eventBattle", "timeSlotId"],
            &["eventBattle", "scheduleId"],
            &["leagueMatch", "timeSlotId"],
            &["leagueMatch", "scheduleId"],
            &["eventTimeSlotId"],
            &["timeSlotId"],
        ],
    );
    Some(match time_slot {
        Some(time_slot) => format!("{event_id}:{time_slot}"),
        None => event_id,
    })
}

fn event_group_identity(raw: &serde_json::Value) -> Option<(String, String)> {
    let explicit_type = string_at_any(
        raw,
        &[
            &["eventMatch", "participationType"],
            &["eventMatch", "groupType"],
            &["eventMatch", "division"],
            &["eventMatch", "category"],
            &["eventBattle", "participationType"],
            &["eventBattle", "groupType"],
            &["eventBattle", "division"],
            &["eventBattle", "category"],
            &["event", "participationType"],
            &["leagueMatch", "participationType"],
            &["leagueMatch", "groupType"],
            &["leagueMatch", "division"],
        ],
    )
    .map(|value| value.to_ascii_uppercase());
    let is_solo = bool_at_any(
        raw,
        &[
            &["eventMatch", "isSolo"],
            &["eventBattle", "isSolo"],
            &["event", "isSolo"],
            &["leagueMatch", "isSolo"],
        ],
    )
    .or_else(|| explicit_type.as_deref().map(|kind| kind == "SOLO"));

    if is_solo == Some(true) {
        return Some(("SOLO".to_owned(), "solo".to_owned()));
    }

    let group_id = identifier_at_any(
        raw,
        &[
            &["eventMatch", "groupId"],
            &["eventMatch", "partyId"],
            &["eventMatch", "teamId"],
            &["eventMatch", "group", "id"],
            &["eventMatch", "party", "id"],
            &["eventMatch", "team", "id"],
            &["eventBattle", "groupId"],
            &["eventBattle", "partyId"],
            &["eventBattle", "teamId"],
            &["eventBattle", "group", "id"],
            &["eventBattle", "party", "id"],
            &["eventBattle", "team", "id"],
            &["leagueMatch", "groupId"],
            &["leagueMatch", "partyId"],
            &["leagueMatch", "teamId"],
            &["leagueMatch", "group", "id"],
            &["leagueMatch", "party", "id"],
            &["leagueMatch", "team", "id"],
            &["eventGroupId"],
            &["partyId"],
        ],
    );
    let group_roster = group_roster_id(raw);
    let group_id = group_id.or(group_roster)?;
    let division = match explicit_type.as_deref() {
        Some("DUO") | Some("PAIR") => "DUO",
        Some("TEAM") | Some("GROUP") => "TEAM",
        _ => "GROUP",
    };
    Some((division.to_owned(), group_id))
}

fn open_teammate_ids(raw: &serde_json::Value) -> Vec<String> {
    let mut ids: Vec<String> = raw
        .pointer("/myTeam/players")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|player| player.get("isMyself").and_then(serde_json::Value::as_bool) != Some(true))
        .filter_map(stable_player_id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// SplatNet's battle player ids are base64 of `VsPlayer-u-…:RECENT:<battle>:u-…`, so they
/// differ in every battle; the last segment is the player's stable id.
fn stable_player_id(player: &serde_json::Value) -> Option<String> {
    let id = player
        .get("id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())?;
    let decoded = STANDARD
        .decode(id)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let player_id = decoded
        .as_deref()
        .and_then(|text| text.rsplit_once(':'))
        .map_or(id, |(_, player_id)| player_id);
    Some(player_id.to_owned())
}

fn group_roster_id(raw: &serde_json::Value) -> Option<String> {
    let paths: &[&[&str]] = &[
        &["eventMatch", "group", "members"],
        &["eventMatch", "group", "players"],
        &["eventMatch", "party", "members"],
        &["eventMatch", "party", "players"],
        &["eventMatch", "team", "members"],
        &["eventMatch", "team", "players"],
        &["eventBattle", "group", "members"],
        &["eventBattle", "group", "players"],
        &["eventBattle", "party", "members"],
        &["eventBattle", "party", "players"],
        &["eventBattle", "team", "members"],
        &["eventBattle", "team", "players"],
        &["leagueMatch", "group", "members"],
        &["leagueMatch", "group", "players"],
        &["leagueMatch", "party", "members"],
        &["leagueMatch", "party", "players"],
        &["leagueMatch", "team", "members"],
        &["leagueMatch", "team", "players"],
    ];
    let mut members = paths.iter().find_map(|path| {
        let mut value = raw;
        for key in *path {
            value = value.get(*key)?;
        }
        value.as_array().map(|members| {
            members
                .iter()
                .map(|member| identifier_at_any(member, &[&["id"], &["playerId"], &["nameId"]]))
                .collect::<Option<Vec<_>>>()
        })
    })??;
    if members.is_empty() {
        return None;
    }
    members.sort_unstable();
    Some(members.join(","))
}

fn string_at_any(value: &serde_json::Value, paths: &[&[&str]]) -> Option<String> {
    paths.iter().find_map(|path| {
        let mut current = value;
        for key in *path {
            current = current.get(*key)?;
        }
        current.as_str().map(ToOwned::to_owned)
    })
}

fn bool_at_any(value: &serde_json::Value, paths: &[&[&str]]) -> Option<bool> {
    paths.iter().find_map(|path| {
        let mut current = value;
        for key in *path {
            current = current.get(*key)?;
        }
        current.as_bool()
    })
}

fn identifier_at_any(value: &serde_json::Value, paths: &[&[&str]]) -> Option<String> {
    paths.iter().find_map(|path| {
        let mut current = value;
        for key in *path {
            current = current.get(*key)?;
        }
        current
            .as_str()
            .map(ToOwned::to_owned)
            .or_else(|| current.as_i64().map(|identifier| identifier.to_string()))
    })
}

fn event_power_is_placed(item: &ArchivedBattle, older: &[&ArchivedBattle]) -> bool {
    let Some(track @ PowerTrack::EventMatch { .. }) = power_track(item) else {
        // Without stable event and participation identifiers, the rating cannot be safely
        // separated from another event or a different group.
        return false;
    };
    1 + older
        .iter()
        .filter(|candidate| power_track(candidate).as_ref() == Some(&track))
        .take(4)
        .count()
        >= 5
}

/// Games it takes to place a power.
const PLACEMENT_BATTLES: u32 = 5;

/// Anarchy Open rates groups only, and every schedule rotation or roster change places the
/// power again over five games. SplatNet does not flag group play, but a placing group's games
/// carry `bankaraPower` without a power, while solo games carry `bankaraPower: null`.
/// Placement games are counted back within the rotation until a solo or rated game, or until
/// the teammates share nobody with the later games; exempted losses and void games do not
/// count. A partly changed roster goes unnoticed, so a count that reaches the placement games
/// without a power leaves the progress unknown.
fn open_power_placement(
    item: &ArchivedBattle,
    older: &[&ArchivedBattle],
) -> Option<PowerPlacement> {
    let mut group = open_placement_teammates(item)?;
    let rotation = schedule_rotation(item.record.played_time.as_deref());
    let mut results = PlacementRecord::default();
    results.count(&item.record);
    for candidate in older
        .iter()
        .filter(|candidate| mode_level_delta_track(candidate).is_some())
    {
        if rotation.is_none()
            || schedule_rotation(candidate.record.played_time.as_deref()) != rotation
        {
            break;
        }
        let Some(teammates) = open_placement_teammates(candidate) else {
            break;
        };
        group.retain(|id| teammates.contains(id));
        if group.is_empty() {
            break;
        }
        results.count(&candidate.record);
    }
    Some(results.placement())
}

fn open_placement_teammates(item: &ArchivedBattle) -> Option<Vec<String>> {
    match power_track(item)? {
        PowerTrack::AnarchyOpen {
            teammate_ids,
            measuring: true,
            ..
        } => Some(teammate_ids),
        _ => None,
    }
}

fn challenge_season(played_time: Option<&str>) -> Option<u32> {
    let time = played_time?;
    let year = time.get(..4)?.parse::<u32>().ok()?;
    let month = time.get(5..7)?.parse::<u32>().ok()?;
    // Seasons begin in March, June, September and December.
    (1..=12).contains(&month).then_some(year * 4 + month / 3)
}

fn tracked_power_placement(
    item: &ArchivedBattle,
    older: &[&ArchivedBattle],
    track: Option<&PowerTrack>,
) -> PowerPlacement {
    let Some(track) = track else {
        return PowerPlacement { record: None };
    };
    let challenge = matches!(track, PowerTrack::AnarchyChallenge { .. });
    let season = challenge_season(item.record.played_time.as_deref());
    let mut results = PlacementRecord::default();
    results.count(&item.record);
    for (index, candidate) in older.iter().enumerate() {
        if challenge
            && (season.is_none()
                || challenge_season(candidate.record.played_time.as_deref()) != season)
        {
            break;
        }
        if power_track(candidate).as_ref() != Some(track) {
            continue;
        }
        if candidate.record.power.is_some()
            && (challenge || event_power_is_placed(candidate, &older[index + 1..]))
        {
            break;
        }
        results.count(&candidate.record);
        if results.wins + results.losses >= PLACEMENT_BATTLES {
            break;
        }
    }
    results.placement()
}

/// Schedules rotate every two hours from even UTC hours; SplatNet's battle times are UTC (`…Z`).
fn schedule_rotation(played_time: Option<&str>) -> Option<(&str, u32)> {
    let played_time = played_time.filter(|time| time.ends_with('Z'))?;
    let (date, time) = played_time.split_once('T')?;
    let hour = time.get(..2)?.parse::<u32>().ok()?;
    Some((date, hour / 2))
}

fn to_overlay_battle(item: &ArchivedBattle, older: &[&ArchivedBattle]) -> OverlayBattle {
    let current_track = power_track(item);
    let power = if item.record.mode == "PRIVATE_BATTLE"
        || (item.record.mode == "EVENT_MATCH" && !event_power_is_placed(item, older))
    {
        None
    } else {
        item.record.power
    };
    // Anarchy Open and events measure a new rating over a few games that report no power;
    // powers before those games belong to an earlier rating.
    let rated_in_runs = mode_level_delta_track(item).is_some() || item.record.mode == "EVENT_MATCH";
    let power_delta = power.and_then(|current_power| {
        if mode_level_delta_track(item).is_none() && current_track.is_none() {
            return None;
        }
        let mut previous_power = None;
        for (index, candidate) in older.iter().enumerate() {
            if !same_power_delta_track(item, candidate) {
                continue;
            }
            let Some(candidate_power) = candidate.record.power else {
                if rated_in_runs {
                    break;
                }
                continue;
            };
            if item.record.mode == "EVENT_MATCH"
                && !event_power_is_placed(candidate, &older[index + 1..])
            {
                continue;
            }
            if (candidate_power - current_power).abs() > 0.0001 {
                previous_power = Some(candidate_power);
                break;
            }
        }
        // A newly rated track starts at +0; an unplaced track has no current power,
        // so the outer `and_then` keeps both values absent until a rating exists.
        Some(previous_power.map_or(0.0, |previous| current_power - previous))
    });

    OverlayBattle {
        id: item.record.id.clone(),
        played_time: item.record.played_time.clone(),
        mode: item.record.mode.clone(),
        bankara_mode: item.record.bankara_mode.clone(),
        rule: item.record.rule.clone(),
        judgement: item.record.judgement.clone(),
        power,
        power_kind: (item.record.mode != "PRIVATE_BATTLE")
            .then(|| item.record.power_kind.clone())
            .flatten(),
        power_delta,
        power_placement: match (
            item.record.mode.as_str(),
            item.record.bankara_mode.as_deref(),
        ) {
            ("BANKARA", Some("OPEN")) => open_power_placement(item, older),
            ("BANKARA", Some("CHALLENGE")) | ("EVENT_MATCH", _) if power.is_none() => {
                Some(tracked_power_placement(item, older, current_track.as_ref()))
            }
            _ => None,
        },
        weapon_name: item.record.weapon.clone(),
        weapon_image: None,
        kills: item.record.kills,
        assists: item.record.assists,
        deaths: item.record.deaths,
        specials: item.record.specials,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn battle(
        id: &str,
        played_time: &str,
        mode: &str,
        power: Option<f64>,
        judgement: &str,
    ) -> ArchivedBattle {
        ArchivedBattle {
            record: BattleRecord {
                id: id.to_owned(),
                played_time: Some(played_time.to_owned()),
                mode: mode.to_owned(),
                bankara_mode: None,
                rule: Some("Clam Blitz".to_owned()),
                stage: None,
                judgement: Some(judgement.to_owned()),
                player_name: None,
                weapon: None,
                paint: None,
                power,
                power_kind: power.map(|_| "x".to_owned()),
                kills: Some(9),
                assists: Some(2),
                deaths: Some(5),
                specials: None,
            },
            raw: serde_json::json!({ "id": id }),
        }
    }

    #[test]
    fn builds_card_state_and_keeps_the_last_power_change() {
        let cache = HistoryCache {
            schema_version: 1,
            fetched_at_ms: 1,
            battles: vec![
                battle(
                    "latest",
                    "2026-09-22T03:00:00Z",
                    "X_MATCH",
                    Some(2020.0),
                    "WIN",
                ),
                battle(
                    "same",
                    "2026-09-22T02:00:00Z",
                    "X_MATCH",
                    Some(2020.0),
                    "LOSE",
                ),
                battle(
                    "changed",
                    "2026-09-22T01:00:00Z",
                    "X_MATCH",
                    Some(2000.0),
                    "WIN",
                ),
            ],
            coop: Vec::new(),
        };

        let state = OverlayState::from_history(&cache);
        let selected = state.selected.unwrap();
        assert_eq!(selected.id, "latest");
        assert_eq!(selected.power_delta, Some(20.0));
        assert_eq!(selected.kills, Some(9));
        assert_eq!(state.recent_summary.sample_size, 3);
        assert_eq!(state.recent_summary.win, 2);
        assert_eq!(state.recent_summary.lose, 1);
        assert!((state.recent_summary.win_rate - 200.0 / 3.0).abs() < 0.0001);
    }

    #[test]
    fn ignores_regular_battles_in_recent_summary_and_selection() {
        let cache = HistoryCache {
            schema_version: 1,
            fetched_at_ms: 1,
            battles: vec![battle(
                "regular",
                "2026-09-22T04:00:00Z",
                "REGULAR",
                None,
                "WIN",
            )],
            coop: Vec::new(),
        };

        let state = OverlayState::from_history(&cache);
        assert!(state.selected.is_none());
        assert_eq!(state.recent_summary.sample_size, 0);
    }

    #[test]
    fn keeps_missing_personal_result_as_missing_kad() {
        let mut record = battle(
            "no-result",
            "2026-09-22T04:00:00Z",
            "X_MATCH",
            Some(2019.8),
            "DEEMED_LOSE",
        );
        record.record.kills = None;
        record.record.assists = None;
        record.record.deaths = None;
        let state = OverlayState::from_history(&HistoryCache {
            schema_version: 1,
            fetched_at_ms: 1,
            battles: vec![record],
            coop: Vec::new(),
        });
        let selected = state.selected.unwrap();
        assert_eq!(selected.kills, None);
        assert_eq!(selected.assists, None);
        assert_eq!(selected.deaths, None);
    }

    #[test]
    fn x_power_delta_is_scoped_to_each_rule() {
        let mut clam_latest = battle(
            "clam-latest",
            "2026-09-22T03:00:00Z",
            "X_MATCH",
            Some(2020.0),
            "WIN",
        );
        clam_latest.raw["vsRule"] = serde_json::json!({"rule":"CLAM"});
        let mut tower = battle(
            "tower",
            "2026-09-22T02:00:00Z",
            "X_MATCH",
            Some(2100.0),
            "WIN",
        );
        tower.raw["vsRule"] = serde_json::json!({"rule":"LOFT"});
        let mut clam_previous = battle(
            "clam-previous",
            "2026-09-22T01:00:00Z",
            "X_MATCH",
            Some(2000.0),
            "WIN",
        );
        clam_previous.raw["vsRule"] = serde_json::json!({"rule":"CLAM"});

        let state = OverlayState::from_history(&HistoryCache {
            schema_version: 1,
            fetched_at_ms: 1,
            battles: vec![clam_latest, tower, clam_previous],
            coop: Vec::new(),
        });
        assert_eq!(state.selected.unwrap().power_delta, Some(20.0));
    }

    #[test]
    fn challenge_power_delta_is_scoped_to_weapon() {
        let mut weapon_a_latest = challenge_battle("weapon-a-latest", "03:00", 2010.0, "weapon-a");
        let weapon_b = challenge_battle("weapon-b", "02:00", 1900.0, "weapon-b");
        let weapon_a_previous = challenge_battle("weapon-a-old", "01:00", 2000.0, "weapon-a");
        weapon_a_latest.record.judgement = Some("WIN".to_owned());

        let state = OverlayState::from_history(&HistoryCache {
            schema_version: 1,
            fetched_at_ms: 1,
            battles: vec![weapon_a_latest, weapon_b, weapon_a_previous],
            coop: Vec::new(),
        });
        assert_eq!(state.selected.unwrap().power_delta, Some(10.0));
    }

    #[test]
    fn open_power_delta_is_scoped_to_mode_instead_of_team() {
        let latest = open_battle("latest", "03:00", 1748.4, &["alpha", "beta"]);
        let mut other_team = open_battle("other-team", "02:00", 2000.0, &["gamma", "delta"]);
        other_team.record.power_kind = Some("different".to_owned());
        let previous = open_battle("previous", "01:00", 1700.0, &["beta", "alpha"]);

        let state = OverlayState::from_history(&HistoryCache {
            schema_version: 1,
            fetched_at_ms: 1,
            battles: vec![latest, other_team, previous],
            coop: Vec::new(),
        });
        assert!((state.selected.unwrap().power_delta.unwrap() + 251.6).abs() < 0.0001);
    }

    #[test]
    fn open_power_delta_restarts_after_the_games_that_re_measure_it() {
        let open_delta = |battles: Vec<ArchivedBattle>| {
            OverlayState::from_history(&HistoryCache {
                schema_version: 1,
                fetched_at_ms: 1,
                battles,
                coop: Vec::new(),
            })
            .selected
            .unwrap()
            .power_delta
        };
        // An earlier session, then four games without a power while the game re-measures it.
        let earlier = open_battle("earlier", "01:00", 1800.0, &["me", "a"]);
        let measuring: Vec<_> = ["02:10", "02:20", "02:30", "02:40"]
            .iter()
            .enumerate()
            .map(|(index, time)| {
                let mut item = open_battle(&format!("measuring-{index}"), time, 0.0, &["me", "b"]);
                item.record.power = None;
                item
            })
            .collect();
        let first_rated = open_battle("first-rated", "02:50", 1900.0, &["me", "c"]);
        let next = open_battle("next", "03:00", 1912.5, &["me", "d"]);

        // The first rated game of the new run starts at +0 instead of comparing with 1800.
        let mut battles = vec![earlier.clone(), first_rated.clone()];
        battles.extend(measuring.iter().cloned());
        assert_eq!(open_delta(battles), Some(0.0));

        // Later games compare within the run.
        let mut battles = vec![earlier, first_rated, next];
        battles.extend(measuring);
        assert_eq!(open_delta(battles), Some(12.5));
    }

    #[test]
    fn open_group_placement_counts_games_of_the_current_rotation() {
        let placing = serde_json::json!({ "power": null });
        // 00:00–02:00 UTC is another rotation, so 02:00 starts the placement over.
        let mut battles = vec![
            splatnet_open_battle("last-rotation", "01:50", placing.clone(), &["friend", "a"]),
            splatnet_open_battle("first", "02:05", placing.clone(), &["friend", "b"]),
        ];
        assert_eq!(
            selected(battles.clone()).power_placement,
            Some(PowerPlacement {
                record: Some(PlacementRecord { wins: 1, losses: 0 })
            })
        );

        battles.push(splatnet_open_battle(
            "second",
            "02:15",
            placing,
            &["friend", "c"],
        ));
        let card = selected(battles);
        assert_eq!(card.power, None);
        assert_eq!(card.power_delta, None);
        assert_eq!(
            card.power_placement,
            Some(PowerPlacement {
                record: Some(PlacementRecord { wins: 2, losses: 0 })
            })
        );
    }

    #[test]
    fn solo_and_rated_open_battles_have_no_placement() {
        let solo = splatnet_open_battle("solo", "02:05", serde_json::Value::Null, &["a", "b"]);
        assert_eq!(selected(vec![solo]).power_placement, None);

        let rated = splatnet_open_battle(
            "rated",
            "02:05",
            serde_json::json!({ "power": 1876.5 }),
            &["friend", "a"],
        );
        let card = selected(vec![rated]);
        assert_eq!(card.power, Some(1876.5));
        assert_eq!(card.power_placement, None);
    }

    #[test]
    fn open_placement_restarts_for_another_group() {
        let placing = serde_json::json!({ "power": null });
        let played = |battles: Vec<ArchivedBattle>| {
            selected(battles)
                .power_placement?
                .record
                .map(|record| record.wins)
        };

        // A rated game ends a placement; placing again means the group changed.
        let battles = vec![
            splatnet_open_battle("placing", "02:05", placing.clone(), &["friend", "a"]),
            splatnet_open_battle(
                "rated",
                "02:15",
                serde_json::json!({ "power": 1876.5 }),
                &["friend", "b"],
            ),
            splatnet_open_battle("joined", "02:25", placing.clone(), &["friend", "new"]),
        ];
        assert_eq!(played(battles), Some(1));

        // A solo game in between.
        let battles = vec![
            splatnet_open_battle("placing", "02:05", placing.clone(), &["friend", "a"]),
            splatnet_open_battle("solo", "02:15", serde_json::Value::Null, &["b", "c"]),
            splatnet_open_battle("again", "02:25", placing.clone(), &["friend", "d"]),
        ];
        assert_eq!(played(battles), Some(1));

        // Teammates that share nobody with the earlier games are another group.
        let battles = vec![
            splatnet_open_battle("old-group", "02:05", placing.clone(), &["old", "a"]),
            splatnet_open_battle("new-group", "02:15", placing, &["new", "b"]),
        ];
        assert_eq!(played(battles), Some(1));
    }

    #[test]
    fn exempted_and_void_games_do_not_count_toward_placement() {
        let placing = serde_json::json!({ "power": null });
        let mut exempted =
            splatnet_open_battle("exempted", "02:15", placing.clone(), &["friend", "b"]);
        exempted.record.judgement = Some("EXEMPTED_LOSE".to_owned());
        let mut void = splatnet_open_battle("void", "02:25", placing.clone(), &["friend", "c"]);
        void.record.judgement = Some("DRAW".to_owned());
        let battles = vec![
            splatnet_open_battle("first", "02:05", placing.clone(), &["friend", "a"]),
            exempted,
            void,
            splatnet_open_battle("second", "02:35", placing, &["friend", "d"]),
        ];
        assert_eq!(
            selected(battles).power_placement.unwrap().record,
            Some(PlacementRecord { wins: 2, losses: 0 })
        );
    }

    #[test]
    fn open_placement_progress_is_unknown_past_the_placement_games() {
        // Five games without a power: someone in the group changed somewhere in between.
        let battles = (0..5)
            .map(|index| {
                splatnet_open_battle(
                    &format!("placing-{index}"),
                    &format!("02:{index}5"),
                    serde_json::json!({ "power": null }),
                    &["friend", &format!("random-{index}")],
                )
            })
            .collect();
        assert_eq!(
            selected(battles).power_placement,
            Some(PowerPlacement { record: None })
        );
    }

    #[test]
    fn event_match_delta_restarts_after_the_games_that_re_measure_it() {
        let card_power = |battles: &[ArchivedBattle]| {
            let selected = OverlayState::from_history(&HistoryCache {
                schema_version: 1,
                fetched_at_ms: 1,
                battles: battles.to_vec(),
                coop: Vec::new(),
            })
            .selected
            .unwrap();
            (selected.power, selected.power_delta)
        };
        // SplatNet's event battles carry the event but no team id, and no power over the
        // first four games while the game measures it.
        let measuring = |event_id: &str, minute: u32| {
            (0..4)
                .map(|index| {
                    league_event_battle(
                        &format!("{event_id}-measuring-{}", minute + index),
                        &format!("2026-09-22T00:{:02}:00Z", minute + index),
                        None,
                        event_id,
                        None,
                    )
                })
                .collect::<Vec<_>>()
        };
        let mut battles = measuring("event-a", 0);
        battles.push(league_event_battle(
            "a-first",
            "2026-09-22T00:04:00Z",
            Some(1800.0),
            "event-a",
            None,
        ));
        assert_eq!(card_power(&battles), (Some(1800.0), Some(0.0)));

        // Another event is neither compared nor ends this event's rating.
        battles.extend(measuring("event-b", 10));
        battles.push(league_event_battle(
            "b-first",
            "2026-09-22T00:14:00Z",
            Some(2400.0),
            "event-b",
            None,
        ));
        battles.push(league_event_battle(
            "a-second",
            "2026-09-22T00:20:00Z",
            Some(1820.0),
            "event-a",
            None,
        ));
        assert_eq!(card_power(&battles), (Some(1820.0), Some(20.0)));

        // A later period re-measures the power, so its first rated game starts at +0.
        battles.extend(measuring("event-a", 30));
        battles.push(league_event_battle(
            "a-re-measured",
            "2026-09-22T00:34:00Z",
            Some(1850.0),
            "event-a",
            None,
        ));
        assert_eq!(card_power(&battles), (Some(1850.0), Some(0.0)));
    }

    #[test]
    fn challenge_placement_counts_only_the_current_weapons_matches_in_the_season() {
        let mut other_weapon = challenge_battle("other-weapon", "02:15", 0.0, "other");
        other_weapon.record.power = None;
        let mut win = challenge_battle("win", "02:05", 0.0, "weapon");
        win.record.power = None;
        let mut loss = challenge_battle("loss", "02:25", 0.0, "weapon");
        loss.record.power = None;
        loss.record.judgement = Some("LOSE".to_owned());
        let mut last_season = win.clone();
        last_season.record.id = "last-season".to_owned();
        last_season.record.played_time = Some("2026-08-31T23:55:00Z".to_owned());

        let card = selected(vec![last_season, win, other_weapon, loss]);
        assert_eq!(
            card.power_placement.unwrap().record,
            Some(PlacementRecord { wins: 1, losses: 1 })
        );
    }

    #[test]
    fn event_match_power_is_hidden_until_five_matches_are_placed() {
        let battles = (1..=4)
            .map(|index| {
                let mut item = event_battle(
                    &format!("solo-{index}"),
                    &format!("2026-09-22T00:0{index}:00Z"),
                    Some(1800.0 + f64::from(index)),
                    "event-a",
                    "slot-1",
                    true,
                    None,
                );
                if index == 4 {
                    item.record.judgement = Some("LOSE".to_owned());
                }
                item
            })
            .collect();
        let state = OverlayState::from_history(&HistoryCache {
            schema_version: 1,
            fetched_at_ms: 1,
            battles,
            coop: Vec::new(),
        });
        let selected = state.selected.unwrap();
        assert_eq!(selected.mode, "EVENT_MATCH");
        assert_eq!(selected.power, None);
        assert_eq!(selected.power_delta, None);
        assert_eq!(
            selected.power_placement.unwrap().record,
            Some(PlacementRecord { wins: 3, losses: 1 })
        );
    }

    #[test]
    fn private_battle_keeps_only_combat_stats_without_power() {
        let mut item = battle(
            "private",
            "2026-09-22T04:00:00Z",
            "PRIVATE_BATTLE",
            Some(2400.0),
            "WIN",
        );
        item.record.power_kind = Some("x".to_owned());
        let state = OverlayState::from_history(&HistoryCache {
            schema_version: 1,
            fetched_at_ms: 1,
            battles: vec![item],
            coop: Vec::new(),
        });

        let selected = state.selected.unwrap();
        assert_eq!(selected.power, None);
        assert_eq!(selected.power_delta, None);
        assert_eq!(selected.kills, Some(9));
        assert_eq!(selected.deaths, Some(5));
        assert_eq!(selected.power_kind, None);
    }

    #[test]
    fn event_match_power_is_unavailable_without_stable_track_identity() {
        let item = battle(
            "event-without-track",
            "2026-09-22T04:00:00Z",
            "EVENT_MATCH",
            Some(1842.6),
            "WIN",
        );
        let state = OverlayState::from_history(&HistoryCache {
            schema_version: 1,
            fetched_at_ms: 1,
            battles: vec![item],
            coop: Vec::new(),
        });
        let selected = state.selected.unwrap();
        assert_eq!(selected.power, None);
        assert_eq!(selected.power_delta, None);
    }

    #[test]
    fn event_match_power_and_delta_are_scoped_to_event_slot_and_group() {
        let mut battles = Vec::new();
        for index in 1..=5 {
            battles.push(event_battle(
                &format!("solo-{index}"),
                &format!("2026-09-22T00:0{index}:00Z"),
                Some(1800.0 + f64::from(index)),
                "event-a",
                "slot-1",
                true,
                None,
            ));
        }
        battles.push(event_battle(
            "other-group",
            "2026-09-22T00:06:00Z",
            Some(2400.0),
            "event-a",
            "slot-1",
            false,
            Some("friends-a"),
        ));
        battles.push(event_battle(
            "other-slot",
            "2026-09-22T00:07:00Z",
            Some(2300.0),
            "event-a",
            "slot-2",
            true,
            None,
        ));
        battles.push(event_battle(
            "other-event",
            "2026-09-22T00:08:00Z",
            Some(2200.0),
            "event-b",
            "slot-1",
            true,
            None,
        ));
        battles.push(event_battle(
            "solo-6",
            "2026-09-22T00:09:00Z",
            Some(1815.0),
            "event-a",
            "slot-1",
            true,
            None,
        ));

        let state = OverlayState::from_history(&HistoryCache {
            schema_version: 1,
            fetched_at_ms: 1,
            battles,
            coop: Vec::new(),
        });
        let selected = state.selected.unwrap();
        assert_eq!(selected.id, "solo-6");
        assert_eq!(selected.power, Some(1815.0));
        assert_eq!(selected.power_delta, Some(10.0));
    }

    #[test]
    fn event_match_group_power_uses_group_identity_not_solo_rating() {
        let mut battles = Vec::new();
        for index in 1..=5 {
            battles.push(event_battle(
                &format!("group-a-{index}"),
                &format!("2026-09-22T00:0{index}:00Z"),
                Some(1700.0 + f64::from(index)),
                "event-a",
                "slot-1",
                false,
                Some("friends-a"),
            ));
        }
        battles.push(event_battle(
            "group-b",
            "2026-09-22T00:06:00Z",
            Some(2300.0),
            "event-a",
            "slot-1",
            false,
            Some("friends-b"),
        ));
        battles.push(event_battle(
            "group-a-6",
            "2026-09-22T00:07:00Z",
            Some(1715.0),
            "event-a",
            "slot-1",
            false,
            Some("friends-a"),
        ));

        let state = OverlayState::from_history(&HistoryCache {
            schema_version: 1,
            fetched_at_ms: 1,
            battles,
            coop: Vec::new(),
        });
        let selected = state.selected.unwrap();
        assert_eq!(selected.id, "group-a-6");
        assert_eq!(selected.power_delta, Some(10.0));
    }

    #[test]
    fn event_match_uses_league_match_event_and_team_ids() {
        let mut battles = (1..=5)
            .map(|index| {
                league_event_battle(
                    &format!("team-a-{index}"),
                    &format!("2026-09-22T00:0{index}:00Z"),
                    Some(1700.0 + f64::from(index)),
                    "event-a",
                    Some("team-a"),
                )
            })
            .collect::<Vec<_>>();
        battles.push(league_event_battle(
            "team-b-1",
            "2026-09-22T00:06:00Z",
            Some(2300.0),
            "event-a",
            Some("team-b"),
        ));
        battles.push(league_event_battle(
            "team-a-6",
            "2026-09-22T00:07:00Z",
            Some(1715.0),
            "event-a",
            Some("team-a"),
        ));

        let state = OverlayState::from_history(&HistoryCache {
            schema_version: 1,
            fetched_at_ms: 1,
            battles,
            coop: Vec::new(),
        });
        let selected = state.selected.unwrap();
        assert_eq!(selected.id, "team-a-6");
        assert_eq!(selected.power_delta, Some(10.0));
    }

    fn challenge_battle(id: &str, time: &str, power: f64, weapon_id: &str) -> ArchivedBattle {
        let mut item = battle(
            id,
            &format!("2026-09-22T{time}:00Z"),
            "BANKARA",
            Some(power),
            "WIN",
        );
        item.record.bankara_mode = Some("CHALLENGE".to_owned());
        item.record.power_kind = Some("weapon".to_owned());
        item.raw = serde_json::json!({
            "myTeam": { "players": [{ "isMyself": true, "weapon": { "id": weapon_id } }] }
        });
        item
    }

    fn open_battle(id: &str, time: &str, power: f64, player_ids: &[&str]) -> ArchivedBattle {
        let mut item = battle(
            id,
            &format!("2026-09-22T{time}:00Z"),
            "BANKARA",
            Some(power),
            "WIN",
        );
        item.record.bankara_mode = Some("OPEN".to_owned());
        item.record.power_kind = Some("team".to_owned());
        item.raw = serde_json::json!({
            "myTeam": { "players": player_ids.iter().map(|id| serde_json::json!({"id":id})).collect::<Vec<_>>() }
        });
        item
    }

    /// An Anarchy Open battle shaped like SplatNet's: `bankaraPower` is null in solo play and
    /// `{ "power": null }` while a group places, and player ids carry the battle id.
    fn splatnet_open_battle(
        id: &str,
        time: &str,
        bankara_power: serde_json::Value,
        teammates: &[&str],
    ) -> ArchivedBattle {
        let power = bankara_power
            .get("power")
            .and_then(serde_json::Value::as_f64);
        let mut item = open_battle(id, time, 0.0, &[]);
        item.record.power = power;
        let player = |name: &str, is_myself: bool| {
            let battle_time = time.replace(':', "");
            let player_id = format!("VsPlayer-u-me:RECENT:20260922T{battle_time}00_{id}:u-{name}");
            serde_json::json!({ "id": STANDARD.encode(player_id), "isMyself": is_myself })
        };
        let mut players = vec![player("me", true)];
        players.extend(teammates.iter().map(|name| player(name, false)));
        item.raw = serde_json::json!({
            "bankaraMatch": { "mode": "OPEN", "bankaraPower": bankara_power },
            "myTeam": { "players": players }
        });
        item
    }

    fn selected(battles: Vec<ArchivedBattle>) -> OverlayBattle {
        OverlayState::from_history(&HistoryCache {
            schema_version: 1,
            fetched_at_ms: 1,
            battles,
            coop: Vec::new(),
        })
        .selected
        .unwrap()
    }

    fn event_battle(
        id: &str,
        time: &str,
        power: Option<f64>,
        event_id: &str,
        time_slot_id: &str,
        is_solo: bool,
        group_id: Option<&str>,
    ) -> ArchivedBattle {
        let mut item = battle(id, time, "EVENT_MATCH", power, "WIN");
        item.record.power_kind = Some("event".to_owned());
        item.raw = serde_json::json!({
            "eventMatch": {
                "eventId": event_id,
                "timeSlotId": time_slot_id,
                "isSolo": is_solo,
                "groupId": group_id
            }
        });
        item
    }

    fn league_event_battle(
        id: &str,
        time: &str,
        power: Option<f64>,
        event_id: &str,
        team_id: Option<&str>,
    ) -> ArchivedBattle {
        let mut item = battle(id, time, "EVENT_MATCH", power, "WIN");
        item.record.power_kind = Some("event".to_owned());
        item.raw = serde_json::json!({
            "leagueMatch": {
                "leagueMatchEvent": { "id": event_id, "name": "Test Event" },
                "myLeaguePower": power
            }
        });
        if let Some(team_id) = team_id {
            item.raw["leagueMatch"]["teamId"] = serde_json::json!(team_id);
        }
        item
    }
}
