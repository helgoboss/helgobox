use std::iter;

use reaper_high::{Guid, Track};
use reaper_medium::Db;

use base::hash_util::NonCryptoHashMap;
use playtime_clip_engine::base::{Matrix, PlaytimeTrackInputProps};

use crate::infrastructure::proto::{
    ClipAddress, OccasionalMatrixUpdate, OccasionalPlaytimeEngineUpdate, OccasionalTrackUpdate,
    QualifiedOccasionalClipUpdate, QualifiedOccasionalSlotUpdate, QualifiedOccasionalTrackUpdate,
    SlotAddress, occasional_matrix_update, occasional_track_update,
    qualified_occasional_clip_update, qualified_occasional_slot_update,
};

pub fn create_initial_engine_updates() -> Vec<OccasionalPlaytimeEngineUpdate> {
    use crate::infrastructure::proto::generated::occasional_playtime_engine_update::Update;
    fn create(updates: impl Iterator<Item = Update>) -> Vec<OccasionalPlaytimeEngineUpdate> {
        updates
            .into_iter()
            .map(|u| OccasionalPlaytimeEngineUpdate { update: Some(u) })
            .collect()
    }
    let updates = [Update::playtime_license_state(), Update::engine_settings()];
    create(updates.into_iter())
}

pub fn create_initial_matrix_updates(matrix: Option<&Matrix>) -> Vec<OccasionalMatrixUpdate> {
    use occasional_matrix_update::Update;
    fn create(updates: impl Iterator<Item = Update>) -> Vec<OccasionalMatrixUpdate> {
        updates
            .into_iter()
            .map(|u| OccasionalMatrixUpdate { update: Some(u) })
            .collect()
    }
    let matrix_gone_update = || create(iter::once(Update::MatrixExists(false)));
    let Some(matrix) = matrix else {
        return matrix_gone_update();
    };
    let project = matrix.project();
    if !project.is_available() {
        return matrix_gone_update();
    }
    let master_track = project.master_track().expect("project gone");
    let updates = [
        Update::MatrixExists(true),
        Update::master_volume(master_track.volume().to_db_ex(Db::MINUS_INF)),
        Update::click_volume(matrix),
        Update::tempo_tap_volume(matrix),
        Update::pan(master_track.pan().reaper_value()),
        Update::mute(master_track.is_muted()),
        Update::tempo(matrix),
        Update::play_rate(matrix),
        Update::sequencer_play_state(matrix.sequencer().status()),
        Update::complete_persistent_data(matrix),
        Update::history_state(matrix),
        Update::click_enabled(matrix),
        Update::silence_mode(matrix),
        Update::has_unloaded_content(matrix),
        Update::time_signature(project),
        Update::track_list(project),
        Update::simple_mappings(matrix),
        Update::learn_state(matrix),
        Update::active_cell(matrix),
        Update::control_unit_config(matrix),
    ];
    create(updates.into_iter())
}

pub fn create_initial_track_updates(
    matrix: Option<&Matrix>,
) -> Vec<QualifiedOccasionalTrackUpdate> {
    let Some(matrix) = matrix else {
        return vec![];
    };
    let project = matrix.project();
    if !project.is_available() {
        return vec![];
    }
    let track_by_guid: NonCryptoHashMap<Guid, Track> = matrix
        .columns()
        .flat_map(|column| {
            column
                .playback_track()
                .into_iter()
                .cloned()
                .chain(column.effective_recording_track())
        })
        .map(|track| (*track.guid(), track))
        .collect();
    track_by_guid
        .into_iter()
        .map(|(guid, track)| {
            let input_props = PlaytimeTrackInputProps::from_reaper_track(&track);
            use occasional_track_update::Update;
            QualifiedOccasionalTrackUpdate {
                track_id: guid.to_string_without_braces(),
                track_updates: [
                    Update::name(&track),
                    Update::color(&track),
                    Update::input(&track),
                    Update::armed(input_props.armed),
                    Update::input_monitoring(input_props.input_monitoring),
                    Update::mute(track.is_muted()),
                    Update::solo(track.is_solo()),
                    Update::selected(track.is_selected()),
                    Update::volume(track.volume().to_db_ex(Db::MINUS_INF)),
                    Update::pan(track.pan().reaper_value()),
                    Update::normal_fx_chain(&track),
                ]
                .into_iter()
                .map(|update| OccasionalTrackUpdate {
                    update: Some(update),
                })
                .collect(),
            }
        })
        .collect()
}

pub fn create_initial_slot_updates(matrix: Option<&Matrix>) -> Vec<QualifiedOccasionalSlotUpdate> {
    let Some(matrix) = matrix else {
        return vec![];
    };
    let project = matrix.project();
    if !project.is_available() {
        return vec![];
    }
    matrix
        .slots()
        .map(|slot| {
            let play_state = slot.value().play_state();
            let address = SlotAddress {
                column_index: slot.column_index() as u32,
                row_index: slot.value().index() as u32,
            };
            QualifiedOccasionalSlotUpdate {
                slot_address: Some(address),
                update: Some(qualified_occasional_slot_update::Update::play_state(
                    play_state,
                )),
            }
        })
        .collect()
}

pub fn create_initial_clip_updates(matrix: Option<&Matrix>) -> Vec<QualifiedOccasionalClipUpdate> {
    let Some(matrix) = matrix else {
        return vec![];
    };
    let project = matrix.project();
    if !project.is_available() {
        return vec![];
    }
    matrix
        .clip_employments()
        .map(|item| QualifiedOccasionalClipUpdate {
            clip_address: Some(ClipAddress::from_engine(item.address)),
            update: Some(qualified_occasional_clip_update::Update::content_info(
                matrix,
                item.clip_employment,
            )),
        })
        .collect()
}
