use crate::domain::Backbone;
use crate::infrastructure::plugin::{BackboneShell, InstanceShell};
use crate::infrastructure::proto::{
    OccasionalGlobalUpdate, OccasionalInstanceUpdate, QualifiedOccasionalUnitUpdate, Scope,
    Severity, occasional_global_update, occasional_instance_update,
    qualified_occasional_unit_update,
};
use reaper_high::Reaper;
use std::iter;

pub fn create_initial_global_updates() -> Vec<OccasionalGlobalUpdate> {
    use occasional_global_update::Update;
    fn create(updates: impl Iterator<Item = Update>) -> Vec<OccasionalGlobalUpdate> {
        updates
            .into_iter()
            .map(|u| OccasionalGlobalUpdate { update: Some(u) })
            .collect()
    }
    let global_updates = [
        Update::instances(),
        Update::midi_input_devices(),
        Update::midi_output_devices(),
        Update::host_color_scheme(),
        Update::arrangement_play_state(Reaper::get().current_project().play_state()),
        // TODO-high-playtime-after-release Update when changed
        Update::audio_input_channels(),
        Update::resample_modes(),
        // TODO-high This contains insanely many pitch shift modes! Around 800kb of info. Most of them are ReaRea submodes.
        Update::pitch_shift_modes(),
        Update::controller_presets(&BackboneShell::get().controller_preset_manager().borrow()),
        Update::main_presets(&BackboneShell::get().main_preset_manager().borrow()),
        Update::controller_config(&BackboneShell::get().controller_manager().borrow()),
        Update::license_info(&BackboneShell::get().license_manager().borrow()),
        Update::track_input_learn_state(Backbone::get().track_input_learning_track().as_ref()),
        Update::pot_preset_preview_volume(),
        Update::pot_favorite_presets_changed(),
    ];
    create(global_updates.into_iter().chain(Update::update_info()))
}

pub fn create_initial_instance_updates(
    instance_shell: &InstanceShell,
) -> Vec<OccasionalInstanceUpdate> {
    if !instance_shell.processor_context().project_is_available() {
        return vec![];
    }
    use occasional_instance_update::Update;
    fn create(updates: impl Iterator<Item = Update>) -> Vec<OccasionalInstanceUpdate> {
        updates
            .into_iter()
            .map(|u| OccasionalInstanceUpdate { update: Some(u) })
            .collect()
    }
    let fixed_instance_updates = [
        Update::settings(instance_shell),
        Update::units(instance_shell),
    ];
    let reaper_version = Reaper::get().version();
    let reaper_revision = reaper_version.revision();
    let mut warnings = vec![];
    // Check macOS throttle mouse settings
    if cfg!(target_os = "macos")
        && let Ok(var) = Reaper::get().get_preference_ref::<i32>("osxdisplayoptions")
    {
        let flags = *var as u32;
        let wheel_flag = flags & 64 > 0;
        let swipe_flag = flags & 128 > 0;
        let move_flag = flags & 256 > 0;
        if !wheel_flag || !swipe_flag || !move_flag {
            let msg = "At least one of the checkboxes in the REAPER preference \"Options → Preferences/Settings... → General → Advanced UI/system tweaks... → Throttle mouse-events\" is not enabled. This will cause temporary user interface lags in REAPER and Playtime while using the mouse or touchpad in REAPER, e.g. when adjusting the track volume. Enabling all checkboxes will improve your REAPER experience in general, not just when using Playtime!";
            warnings.push(Update::warning(
                Severity::Low,
                Some(Scope::Playtime),
                msg.to_string(),
            ));
        }
    }
    // Playtime checks
    if cfg!(feature = "playtime") {
        #[cfg(feature = "playtime")]
        {
            if playtime_clip_engine::thread_util::setting_thread_prios_failed() {
                let mut msg = "Playtime could not set the desired thread priorities. This may lead to audio dropouts during clip playback and recording.".to_string();
                if cfg!(target_os = "linux") {
                    if reaper_revision < "7.30+dev0116" {
                        msg += " Please update to REAPER 7.31 or newer.";
                    } else {
                        msg += " Make sure your Linux user account has permission to use real-time scheduling.";
                    }
                }
                warnings.push(Update::warning(Severity::High, Some(Scope::Playtime), msg));
            } else if playtime_clip_engine::thread_util::realtime_thread_prios_unavailble() {
                let msg = "Playtime is running without real-time thread priorities. This may lead to audio dropouts during clip playback and recording. Check REAPER's audio device settings and make sure your Linux user account has permission to use real-time scheduling.".to_string();
                warnings.push(Update::warning(Severity::High, Some(Scope::Playtime), msg));
            }
        }
        // Check minimum REAPER version
        if reaper_revision < MIN_REAPER_VERSION_FOR_PLAYTIME {
            let msg = format!(
                "You are using REAPER version {reaper_revision}, which is not optimal for running Playtime. You may experience issues of all kinds (timing, keyboard control, ...)! For an optimal experience, please upgrade to at least REAPER version {MIN_REAPER_VERSION_FOR_PLAYTIME}!"
            );
            warnings.push(Update::warning(Severity::High, Some(Scope::Playtime), msg));
        }
        // Check REAPER preference "Stop/repeat playback at and of project"
        if let Ok(var) = Reaper::get().get_preference_ref::<i32>("stopprojlen") {
            let stop_at_end = *var;
            if stop_at_end > 0 {
                let msg = "You have enabled the REAPER preference \"Options → Preferences/Settings... → Audio → Playback → Stop/repeat playback at end of project\". This prevents Playtime from playing along with your REAPER arrangement if the arrangement is empty or ends prematurely. To ensure smooth operation, we highly recommend disabling this option.";
                warnings.push(Update::warning(
                    Severity::High,
                    Some(Scope::Playtime),
                    msg.to_string(),
                ));
            }
        }
        // Check REAPER preference "Stop/repeat playback at and of project"
        if let Ok(var) = Reaper::get().get_preference_ref::<i32>("audiocloseinactive") {
            let value = *var;
            if value > 0 {
                let msg = "You have enabled the REAPER preference \"Options → Preferences/Settings... → Audio → Close audio device when stopped and application is inactive\". This prevents Playtime from playing clips when REAPER playback is stopped and the REAPER window is not in the foreground. For background playback, we highly recommend disabling this option.";
                warnings.push(Update::warning(
                    Severity::High,
                    Some(Scope::Playtime),
                    msg.to_string(),
                ));
            }
        }
        // Check loopback channels
        match Reaper::get().max_loopback_channel_count() {
            Err(_) => {
                let msg = "\
You're using REAPER 7.85 or earlier, so Playtime can't verify whether enough audio loopback channels are available to record track output.
If you want to use this feature, go to Options → Preferences/Settings → Audio and set \"Virtual loopback audio hardware channels\" to at least 2.
Otherwise, Playtime may produce silent recordings.";
                warnings.push(Update::warning(
                    Severity::Medium,
                    Some(Scope::Playtime),
                    msg.to_string(),
                ));
            }
            Ok(n) if n < 2 => {
                let msg = "\
REAPER has fewer than 2 audio loopback channels configured, so Playtime can't record track audio output.
To use this feature, go to Options → Preferences/Settings → Audio and set \"Virtual loopback audio hardware channels\" to at least 2.";
                warnings.push(Update::warning(
                    Severity::High,
                    Some(Scope::Playtime),
                    msg.to_string(),
                ));
            }
            _ => {}
        }
    }
    create(
        fixed_instance_updates
            .into_iter()
            .chain(iter::once(Update::warnings(warnings))),
    )
}

const MIN_REAPER_VERSION_FOR_PLAYTIME: &str = "7.23";

pub fn create_initial_unit_updates(
    instance_shell: &InstanceShell,
) -> Vec<QualifiedOccasionalUnitUpdate> {
    use qualified_occasional_unit_update::Update;
    if !instance_shell.processor_context().project_is_available() {
        return vec![];
    }
    instance_shell
        .all_unit_models()
        .map(|unit_model| {
            let unit_model = unit_model.borrow();
            QualifiedOccasionalUnitUpdate {
                unit_id: unit_model.unit_id().into(),
                update: Some(Update::controller_routing(&unit_model)),
            }
        })
        .collect()
}
