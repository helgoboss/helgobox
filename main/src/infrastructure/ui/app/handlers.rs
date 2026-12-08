use crate::domain::InstanceId;
use crate::infrastructure::plugin::BackboneShell;
use crate::infrastructure::proto;
use crate::infrastructure::proto::{
    EventReply, ProtoRequestHandler, QueryReply, QueryResult, Reply, Request,
    create_initial_global_updates, create_initial_instance_updates, create_initial_unit_updates,
    event_reply, query_result, reply,
};
use crate::infrastructure::ui::{AppCallback, SharedAppInstance};
use anyhow::{Context, anyhow};
use base::Global;
use playtime_clip_engine::base::Matrix;
use tonic::Status;

/// Processes the given request.
///
/// # Errors
///
/// Returns an error if something in the synchronous part of the request processing went wrong.
pub fn process_request(request: Request) -> anyhow::Result<()> {
    let instance_id = request.instance_id.into();
    use crate::infrastructure::proto::request::Value;
    // Extract values
    let request_value = request
        .value
        .context("incoming app request didn't have value")?;
    match request_value {
        // It's a command (fire-and-forget)
        Value::CommandRequest(command_request) => {
            let command_request_value = command_request
                .value
                .context("incoming app command request didn't have value")?;
            process_command_request(instance_id, command_request_value)
                .context("processing command request")?;
            Ok(())
        }
        // It's a query (with async response)
        Value::QueryRequest(query_request) => {
            let query_request_value = query_request
                .query
                .context("incoming app query request didn't have query")?
                .value
                .context("incoming app query didn't have value")?;
            process_query_request(instance_id, query_request.id, query_request_value)
                .context("processing query request")?;
            Ok(())
        }
    }
}

/// The matrix ID should actually always be the same as the instance ID. We use different
/// parameters because one is for identifying the matrix and the other one the destination app
/// instance. In practice, there's a one-to-one relationship between
/// Helgobox instance <=> Matrix instance <=> App instance.
#[cfg(feature = "playtime")]
fn send_initial_matrix_events_to_app<T: Into<event_reply::Value>>(
    instance_id: InstanceId,
    matrix_id: InstanceId,
    create_reply: impl FnOnce(Option<&Matrix>) -> T + Copy,
) -> anyhow::Result<()> {
    let reply = BackboneShell::get()
        .with_clip_matrix(matrix_id, |matrix| create_reply(Some(matrix)).into())
        .unwrap_or_else(|_| create_reply(None).into());
    send_event_reply_to_app(instance_id, reply)
}

fn send_event_reply_to_app(
    instance_id: InstanceId,
    value: event_reply::Value,
) -> anyhow::Result<()> {
    send_to_app(
        instance_id,
        reply::Value::EventReply(EventReply { value: Some(value) }),
    )
}

fn send_query_reply_to_app(
    instance_id: InstanceId,
    req_id: u32,
    future: impl Future<Output = anyhow::Result<query_result::Value, Status>> + Send + 'static,
) {
    Global::future_support().spawn_in_main_thread(async move {
        let query_result_value = future
            .await
            .unwrap_or_else(|error| query_result::Value::Error(error.to_string()));
        let reply_value = reply::Value::QueryReply(QueryReply {
            id: req_id,
            result: Some(QueryResult {
                value: Some(query_result_value),
            }),
        });
        send_to_app(instance_id, reply_value)?;
        Ok(())
    });
}

/// Executes the given command in the main thread.
///
/// # Errors
///
/// Returns an error if the main thread task queue is full.
fn process_command_request(
    instance_id: InstanceId,
    value: proto::command_request::Value,
) -> anyhow::Result<()> {
    // The handler to execute for this command
    let handler = move || {
        // Execute command
        let result = process_command(instance_id, value);
        // Handle possible error
        if let Err(status) = result {
            // Log error
            tracing::error!(msg = "error in asynchronous phase of command request processing", %status);
            // Send it to the app as notification
            let _ = send_to_app(
                instance_id,
                reply::Value::EventReply(EventReply {
                    value: Some(event_reply::Value::ErrorMessage(
                        status.message().to_string(),
                    )),
                }),
            );
        }
    };
    // App versions > 0.23.0 are compiled using Flutter 3.38.8+, which means they are affected
    // by the "Great thread merge"
    // (https://docs.flutter.dev/release/breaking-changes/macos-windows-merged-threads and
    // https://www.youtube.com/watch?v=miW7vCmQwnw&vl=de). This means Flutter calls us from
    // the main thread! This is good news as there are commands which might benefit from that
    // directness. Before that, it was a Flutter-specific thread, and we always had to
    // defer command handling to the main thread (since most of our commands are supposed
    // to be handled in the main thread).
    //
    // Now we could in theory just invoke the command handlers without switching threads. But
    // turns out there are serious issues with that:
    //
    // 1. We must never call back into Dart from the same callstack. That means, command replies
    //    must always be sent when Dart is not on the callstack anymore, e.g. on the next main loop
    //    cycle.
    // 2. Some command handlers on some OS can lead to crashes when Dart is still on the callstack.
    //    Example: Pressing the save button in the Playtime GUI when the project was not saved yet.
    //    This opens REAPER's file-save dialog and - at least on macOS - crashes.
    //
    // (1) can be easily solved by defering only the reply (see commit cb1c687a for a
    // thread-local-based implementation of this idea).
    // (2) can only be solved by finding out which commands exactly have issues when Dart is on the
    // call stack - and treating those differently.
    //
    // Especially (2) is too much trouble and too risky. So we do business as usual and defer
    // handling to the next main thread cycle in general. In the future, we might make exceptions
    // for some commands that can benefit from a "faster turn-around".
    Global::task_support()
        .do_later_in_main_thread_asap(handler)
        .map_err(|e| anyhow!(e))?;
    Ok(())
}

fn process_query_request(
    instance_id: InstanceId,
    req_id: u32,
    query: proto::query::Value,
) -> anyhow::Result<()> {
    use crate::infrastructure::proto::query::Value::*;
    let handler = ProtoRequestHandler;
    match query {
        ProveAuthenticity(req) => {
            send_query_reply_to_app(instance_id, req_id, async move {
                let value = handler.prove_authenticity(req).await?.into_inner();
                Ok(query_result::Value::ProveAuthenticityReply(value))
            });
        }
        GetClipDetail(req) => {
            send_query_reply_to_app(instance_id, req_id, async move {
                let value = handler.get_clip_detail(req).await?.into_inner();
                Ok(query_result::Value::GetClipDetailReply(value))
            });
        }
        GetTrackTemplates(req) => {
            send_query_reply_to_app(instance_id, req_id, async move {
                let value = handler.get_track_templates(req)?.into_inner();
                Ok(query_result::Value::GetTrackTemplatesReply(value))
            });
        }
        GetProjectDir(req) => {
            send_query_reply_to_app(instance_id, req_id, async move {
                let value = handler.get_project_dir(req).await?.into_inner();
                Ok(query_result::Value::GetProjectDirReply(value))
            });
        }
        GetHostInfo(req) => {
            send_query_reply_to_app(instance_id, req_id, async move {
                let value = handler.get_host_info(req).await?.into_inner();
                Ok(query_result::Value::GetHostInfoReply(value))
            });
        }
        GetArrangementInfo(req) => {
            send_query_reply_to_app(instance_id, req_id, async move {
                let value = handler.get_arrangement_info(req).await?.into_inner();
                Ok(query_result::Value::GetArrangementInfoReply(value))
            });
        }
        GetAppSettings(req) => {
            send_query_reply_to_app(instance_id, req_id, async move {
                let value = handler.get_app_settings(req).await?.into_inner();
                Ok(query_result::Value::GetAppSettingsReply(value))
            });
        }
        GetCompartmentData(req) => {
            send_query_reply_to_app(instance_id, req_id, async move {
                let value = handler.get_compartment_data(req)?.into_inner();
                Ok(query_result::Value::GetCompartmentDataReply(value))
            });
        }
        GetCustomInstanceData(req) => {
            send_query_reply_to_app(instance_id, req_id, async move {
                let value = handler.get_custom_instance_data(req)?.into_inner();
                Ok(query_result::Value::GetCustomInstanceDataReply(value))
            });
        }
        GetPotCatalog(req) => {
            send_query_reply_to_app(instance_id, req_id, async move {
                let value = handler.get_pot_catalog(req).await?.into_inner();
                Ok(query_result::Value::GetPotCatalogReply(value))
            });
        }
    }
    Ok(())
}

fn process_command(
    instance_id: InstanceId,
    req: proto::command_request::Value,
) -> Result<(), Status> {
    let handler = ProtoRequestHandler;
    use proto::command_request::Value::*;
    match req {
        // Embedding
        NotifyAppIsReady(req) => {
            // App instance is started. Put the app instance callback at the correct position.
            let ptr = req.app_callback_address as *const ();
            let app_callback: AppCallback = unsafe { std::mem::transmute(ptr) };
            find_app_instance(req.matrix_id.into())
                .map_err(to_status)?
                .borrow_mut()
                .notify_app_is_ready(app_callback);
        }
        SetAppIsInTextEntryMode(req) => {
            find_app_instance(req.matrix_id.into())
                .map_err(to_status)?
                .borrow_mut()
                .notify_app_is_in_text_entry_mode(req.is_in_text_entry_mode);
        }
        // Event subscription commands
        GetOccasionalGlobalUpdates(_) => {
            send_initial_events_to_app(instance_id, create_initial_global_updates)
                .map_err(to_status)?;
        }
        GetOccasionalInstanceUpdates(req) => {
            send_initial_events_to_app(instance_id, || {
                let instance_shell = BackboneShell::get()
                    .find_instance_shell_by_instance_id(req.instance_id.into())
                    .unwrap();
                create_initial_instance_updates(&instance_shell)
            })
            .map_err(to_status)?;
        }
        GetOccasionalUnitUpdates(req) => {
            send_initial_events_to_app(instance_id, || {
                let instance_shell = BackboneShell::get()
                    .find_instance_shell_by_instance_id(req.instance_id.into())
                    .unwrap();
                create_initial_unit_updates(&instance_shell)
            })
            .map_err(to_status)?;
        }
        GetOccasionalPlaytimeEngineUpdates(_) => {
            #[cfg(not(feature = "playtime"))]
            {
                return playtime_not_available();
            }
            #[cfg(feature = "playtime")]
            {
                send_initial_events_to_app(instance_id, proto::create_initial_engine_updates)
                    .map_err(to_status)?;
            }
        }
        GetOccasionalMatrixUpdates(req) => {
            #[cfg(not(feature = "playtime"))]
            {
                let _ = req;
                return playtime_not_available();
            }
            #[cfg(feature = "playtime")]
            {
                send_initial_matrix_events_to_app(
                    instance_id,
                    req.matrix_id.into(),
                    proto::create_initial_matrix_updates,
                )
                .map_err(to_status)?;
            }
        }
        GetOccasionalTrackUpdates(req) => {
            #[cfg(not(feature = "playtime"))]
            {
                let _ = req;
                return playtime_not_available();
            }
            #[cfg(feature = "playtime")]
            {
                send_initial_matrix_events_to_app(
                    instance_id,
                    req.matrix_id.into(),
                    proto::create_initial_track_updates,
                )
                .map_err(to_status)?;
            }
        }
        GetOccasionalSlotUpdates(req) => {
            #[cfg(not(feature = "playtime"))]
            {
                let _ = req;
                return playtime_not_available();
            }
            #[cfg(feature = "playtime")]
            {
                send_initial_matrix_events_to_app(
                    instance_id,
                    req.matrix_id.into(),
                    proto::create_initial_slot_updates,
                )
                .map_err(to_status)?;
            }
        }
        GetOccasionalClipUpdates(req) => {
            #[cfg(not(feature = "playtime"))]
            {
                let _ = req;
                return playtime_not_available();
            }
            #[cfg(feature = "playtime")]
            {
                send_initial_matrix_events_to_app(
                    instance_id,
                    req.matrix_id.into(),
                    proto::create_initial_clip_updates,
                )
                .map_err(to_status)?;
            }
        }
        // Normal commands
        AddLicense(req) => {
            handler.add_license(req)?;
        }
        SaveController(req) => {
            handler.save_controller(req)?;
        }
        DeleteController(req) => {
            handler.delete_controller(req)?;
        }
        TriggerMatrix(req) => {
            handler.trigger_matrix(req)?;
        }
        TriggerInstance(req) => {
            handler.trigger_instance(req)?;
        }
        TriggerGlobal(req) => {
            handler.trigger_global(req)?;
        }
        SetPlaytimeEngineSettings(req) => {
            handler.set_playtime_engine_settings(req)?;
        }
        SetMatrixSettings(req) => {
            handler.set_matrix_settings(req)?;
        }
        SetMatrixTempo(req) => {
            handler.set_matrix_tempo(req)?;
        }
        SetMatrixPlayRate(req) => {
            handler.set_matrix_play_rate(req)?;
        }
        SetMatrixTimeSignature(req) => {
            handler.set_matrix_time_signature(req)?;
        }
        SetMatrixVolume(req) => {
            handler.set_matrix_volume(req)?;
        }
        SetMatrixClickChannel(req) => {
            handler.set_matrix_click_channel(req)?;
        }
        SetMatrixPan(req) => {
            handler.set_matrix_pan(req)?;
        }
        TriggerColumn(req) => {
            handler.trigger_column(req)?;
        }
        TriggerTrack(req) => {
            handler.trigger_track(req)?;
        }
        SetColumnSettings(req) => {
            handler.set_column_settings(req)?;
        }
        SetTrackVolume(req) => {
            handler.set_track_volume(req)?;
        }
        SetTrackPan(req) => {
            handler.set_track_pan(req)?;
        }
        OpenTrackFx(req) => {
            handler.open_track_fx(req)?;
        }
        SetColumnTrack(req) => {
            Global::future_support().spawn_in_main_thread_from_main_thread(async move {
                handler.set_column_track(req).await?;
                Ok(())
            });
        }
        DragColumn(req) => {
            handler.drag_column(req)?;
        }
        SetTrackName(req) => {
            handler.set_track_name(req)?;
        }
        SetTrackColor(req) => {
            handler.set_track_color(req)?;
        }
        SetTrackInput(req) => {
            handler.set_track_input(req)?;
        }
        SetTrackInputMonitoring(req) => {
            handler.set_track_input_monitoring(req)?;
        }
        TriggerRow(req) => {
            handler.trigger_row(req)?;
        }
        SetRowData(req) => {
            handler.set_row_data(req)?;
        }
        DragRow(req) => {
            handler.drag_row(req)?;
        }
        TriggerSlot(req) => {
            handler.trigger_slot(req)?;
        }
        ImportFiles(req) => {
            handler.import_files(req)?;
        }
        DragSlot(req) => {
            handler.drag_slot(req)?;
        }
        DragClip(req) => {
            handler.drag_clip(req)?;
        }
        TriggerClip(req) => {
            handler.trigger_clip(req)?;
        }
        AuditionMidiThroughClip(req) => {
            handler.audition_midi_through_clip(req)?;
        }
        PatchMidiClipContent(req) => {
            handler.patch_midi_clip_content(req)?;
        }
        SetClipName(req) => {
            handler.set_clip_name(req)?;
        }
        SetClipData(req) => {
            handler.set_clip_data(req)?;
        }
        TriggerSequence(req) => {
            handler.trigger_sequence(req)?;
        }
        SetSequenceInfo(req) => {
            handler.set_sequence_info(req)?;
        }
        SetInstanceSettings(req) => {
            handler.set_instance_settings(req)?;
        }
        SetAppSettings(req) => {
            handler.set_app_settings(req)?;
        }
        SaveCustomCompartmentData(req) => {
            handler.save_custom_compartment_data(req)?;
        }
        InsertColumns(req) => {
            handler.insert_columns(req)?;
        }
        SetCustomInstanceData(req) => {
            handler.set_custom_instance_data(req)?;
        }
        TriggerPotPreset(req) => {
            handler.trigger_pot_preset(req)?;
        }
        SetPotPresetPreviewVolume(req) => {
            handler.set_pot_preset_preview_volume(req)?;
        }
        LoadPotPreset(req) => {
            handler.load_pot_preset(req)?;
        }
    }
    Ok(())
}

fn send_to_app(instance_id: InstanceId, reply_value: reply::Value) -> anyhow::Result<()> {
    let app_instance = find_app_instance(instance_id)?;
    let reply = Reply {
        value: Some(reply_value),
    };
    app_instance.borrow().send(reply)?;
    Ok(())
}

fn find_app_instance(instance_id: InstanceId) -> anyhow::Result<SharedAppInstance> {
    let instance_panel = BackboneShell::get()
        .find_instance_panel_by_instance_id(instance_id)
        .ok_or_else(|| anyhow!("Helgobox instance {instance_id} not found"))?;
    Ok(instance_panel.app_instance().clone())
}

fn send_initial_events_to_app<T: Into<event_reply::Value>>(
    instance_id: InstanceId,
    create_reply: impl FnOnce() -> T + Copy,
) -> anyhow::Result<()> {
    let reply = create_reply().into();
    send_event_reply_to_app(instance_id, reply)
}

fn to_status(err: anyhow::Error) -> Status {
    Status::unknown(err.to_string())
}
