use serde::{Deserialize, Serialize};

/// Video focus state granted by the car headunit.
///
/// When focus transitions from `Unfocused` -> `Projected`, the encoder must
/// emit an immediate IDR keyframe so the headunit can decode cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoFocusState {
    Unfocused,
    Projected,
}

/// Audio focus state granted by the car headunit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioFocusState {
    None,
    Gain,
    GainTransientMayDuck,
}

/// Tracks focus transitions and ACK-window flow control for media streaming.
#[derive(Debug, Clone)]
pub struct FocusController {
    video: VideoFocusState,
    audio: AudioFocusState,
    needs_idr: bool,
    unacked_frames: u32,
    max_unacked_frames: u32,
}

impl FocusController {
    pub fn new(max_unacked_frames: u32) -> Self {
        Self {
            video: VideoFocusState::Unfocused,
            audio: AudioFocusState::None,
            needs_idr: true,
            unacked_frames: 0,
            max_unacked_frames: max_unacked_frames.max(1),
        }
    }

    pub fn set_video_focus(&mut self, next: VideoFocusState) {
        if self.video != next && next == VideoFocusState::Projected {
            self.needs_idr = true;
        }
        self.video = next;
    }

    pub fn set_audio_focus(&mut self, next: AudioFocusState) {
        self.audio = next;
    }

    /// Returns true if the encoder should emit an IDR keyframe on the next frame,
    /// and clears the flag.
    pub fn take_needs_idr(&mut self) -> bool {
        let val = self.needs_idr;
        self.needs_idr = false;
        val
    }

    /// Returns true if we are within the headunit's ACK window and can send a video frame.
    pub fn can_send_video_frame(&self) -> bool {
        self.video == VideoFocusState::Projected && self.unacked_frames < self.max_unacked_frames
    }

    pub fn on_frame_sent(&mut self) {
        self.unacked_frames = self.unacked_frames.saturating_add(1);
    }

    pub fn on_frame_acked(&mut self, count: u32) {
        self.unacked_frames = self.unacked_frames.saturating_sub(count);
    }

    pub fn video_focus(&self) -> VideoFocusState {
        self.video
    }

    pub fn audio_focus(&self) -> AudioFocusState {
        self.audio
    }
}
