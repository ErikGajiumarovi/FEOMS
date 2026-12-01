use crate::application::{
    playback::{MonitorEvent, PlaybackSnapshot},
    Command,
};
use crate::domain::{Phase, Track};
use block2::RcBlock;
use objc2::{
    rc::{autoreleasepool, Retained},
    runtime::AnyObject,
};
use objc2_foundation::{NSMutableDictionary, NSNumber, NSString};
use objc2_media_player::*;
use std::{ptr::NonNull, sync::mpsc::Sender};

/// The playback monitor owns all registrations. MediaPlayer callbacks only enqueue
/// commands, so decoding a new track never blocks the system's event handler.
pub fn connect(commands: Sender<MonitorEvent>) -> impl FnMut(PlaybackSnapshot) {
    let mut active = None;
    let mut published = None;
    move |snapshot| {
        autoreleasepool(|_| {
            let state = snapshot.playback;
            if !matches!(state.phase, Phase::Playing | Phase::Paused) {
                active = None;
                published = None;
                return;
            }
            let key = (
                state.phase,
                snapshot.library_revision,
                snapshot.timeline_revision,
            );
            if published == Some(key) {
                return;
            }
            let tracks = &snapshot.library.tracks;
            let Some(index) = tracks
                .iter()
                .position(|t| Some(&t.id) == state.track_id.as_ref())
            else {
                active = None;
                published = None;
                return;
            };
            let media = active.get_or_insert_with(|| MediaSession::new(&commands));
            media.update(
                &tracks[index],
                state.phase,
                state.position_secs,
                index > 0,
                index + 1 < tracks.len(),
            );
            published = Some(key);
        })
    }
}

struct MediaSession {
    info: Retained<MPNowPlayingInfoCenter>,
    center: Retained<MPRemoteCommandCenter>,
    targets: Vec<(Retained<MPRemoteCommand>, Retained<AnyObject>)>,
}

impl MediaSession {
    fn new(commands: &Sender<MonitorEvent>) -> Self {
        // SAFETY: MediaPlayer's singleton accessors and command properties are available on macOS.
        unsafe {
            let center = MPRemoteCommandCenter::sharedCommandCenter();
            let mut targets = Vec::new();
            let mut bind =
                |remote: Retained<MPRemoteCommand>,
                 action: fn(&MPRemoteCommandEvent) -> Option<Command>| {
                    let commands = commands.clone();
                    let handler = RcBlock::new(move |event: NonNull<MPRemoteCommandEvent>| {
                        // MediaPlayer calls synchronously on the main thread. Acknowledge
                        // accepted requests here; the monitor publishes the actual result.
                        if action(event.as_ref()).is_some_and(|command| {
                            commands.send(MonitorEvent::Command(command)).is_ok()
                        }) {
                            MPRemoteCommandHandlerStatus::Success
                        } else {
                            MPRemoteCommandHandlerStatus::CommandFailed
                        }
                    });
                    let target = remote.addTargetWithHandler(&handler);
                    remote.setEnabled(true);
                    targets.push((remote, target));
                };
            bind(center.playCommand(), |_| Some(Command::Resume));
            bind(center.pauseCommand(), |_| Some(Command::Pause));
            bind(center.togglePlayPauseCommand(), |_| {
                Some(Command::TogglePlayback)
            });
            bind(center.stopCommand(), |_| Some(Command::Stop));
            bind(center.nextTrackCommand(), |_| Some(Command::Next));
            bind(center.previousTrackCommand(), |_| Some(Command::Previous));
            bind(
                center.changePlaybackPositionCommand().into_super(),
                |event| {
                    let event = event.downcast_ref::<MPChangePlaybackPositionCommandEvent>()?;
                    Some(Command::Seek {
                        position_secs: event.positionTime(),
                    })
                },
            );
            Self {
                info: MPNowPlayingInfoCenter::defaultCenter(),
                center,
                targets,
            }
        }
    }

    fn update(&self, track: &Track, phase: Phase, position: f64, previous: bool, next: bool) {
        let playing = phase == Phase::Playing;
        // SAFETY: MediaPlayer defines these keys as NSStrings with string or numeric values.
        unsafe {
            let info = NSMutableDictionary::<NSString, AnyObject>::new();
            info.insert(MPMediaItemPropertyTitle, &NSString::from_str(&track.title));
            if let Some(artist) = &track.artist {
                info.insert(MPMediaItemPropertyArtist, &NSString::from_str(artist));
            }
            if let Some(album) = &track.album {
                info.insert(MPMediaItemPropertyAlbumTitle, &NSString::from_str(album));
            }
            if let Some(duration) = track.duration_secs {
                info.insert(
                    MPMediaItemPropertyPlaybackDuration,
                    &NSNumber::numberWithDouble(duration),
                );
            }
            info.insert(
                MPNowPlayingInfoPropertyMediaType,
                &NSNumber::numberWithUnsignedInteger(MPNowPlayingInfoMediaType::Audio.0),
            );
            info.insert(
                MPNowPlayingInfoPropertyElapsedPlaybackTime,
                &NSNumber::numberWithDouble(position),
            );
            info.insert(
                MPNowPlayingInfoPropertyPlaybackRate,
                &NSNumber::numberWithDouble(if playing { 1.0 } else { 0.0 }),
            );
            self.center.previousTrackCommand().setEnabled(previous);
            self.center.nextTrackCommand().setEnabled(next);
            self.center
                .changePlaybackPositionCommand()
                .setEnabled(track.duration_secs.is_some_and(|v| v > 0.0));
            self.info.setNowPlayingInfo(Some(&info));
            self.info.setPlaybackState(if playing {
                MPNowPlayingPlaybackState::Playing
            } else {
                MPNowPlayingPlaybackState::Paused
            });
        }
    }
}

impl Drop for MediaSession {
    fn drop(&mut self) {
        // SAFETY: Targets stay alive until after removal from their respective commands.
        autoreleasepool(|_| unsafe {
            for (command, target) in &self.targets {
                command.setEnabled(false);
                command.removeTarget(Some(target));
            }
            self.info
                .setPlaybackState(MPNowPlayingPlaybackState::Stopped);
            self.info.setNowPlayingInfo(None);
        });
    }
}
