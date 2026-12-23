// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Taking a finished video apart, so a caller can rebuild it: where its
//! picture cuts, what each shot is like, how loud it is, where somebody
//! speaks and where the beats fall. The finding is `concat-footage`'s and
//! `concat-speech`'s; this puts it in the contract's words and runs it as
//! a job.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use concat_core::Halt;
use concat_footage::shots::{Change, Shots};
use concat_footage::sound::{LEVELS, SILENT, Sound};
use concat_host::{AppDirs, media};

use crate::message::{
    BeatInfo, CutInfo, CutKind, MediaAnalysis, ShotInfo, SoundInfo, Span, Started,
};
use crate::{Api, ApiError, ErrorCode, Event, Picture, encode_picture, halt_error};

/// Loudness figures a second in a [`SoundInfo`]: enough to see a pause or
/// a hit, few enough for an agent to read a whole video's.
const LOUDNESS_PER_SECOND: usize = 2;
/// The widest still [`frame`] hands back, and what it is when not asked.
const FRAME_WIDTH_MOST: u32 = 3840;
const FRAME_WIDTH: u32 = 1280;

impl Api {
    /// [`crate::Request::MediaAnalyze`].
    pub(crate) fn analyze(&mut self, file: String) -> Result<Started, ApiError> {
        // A file that does not open is refused here, not a job later.
        media::probe(&file).map_err(ApiError::failed)?;
        let started = Started {
            job: self.jobs.mint(),
            path: file.clone(),
            output: String::new(),
        };
        let job = started.job.clone();
        let dirs = self.dirs.clone();
        let events = Arc::clone(&self.events);
        self.stoppable(
            started,
            "media analysis",
            usize::MAX,
            move |cancel, threads| {
                let said = |stage: &str, fraction: f32| {
                    events(Event::MediaProgress {
                        job: job.clone(),
                        file: file.clone(),
                        stage: stage.to_owned(),
                        fraction,
                    });
                };
                match analysis(&dirs, &file, threads, cancel, &said) {
                    Ok(analysis) => Event::MediaDone {
                        job: job.clone(),
                        file: file.clone(),
                        analysis: Box::new(analysis),
                    },
                    Err(halt) => Event::MediaFailed {
                        job: job.clone(),
                        file: file.clone(),
                        error: halt_error(halt, "The analysis was cancelled"),
                    },
                }
            },
        )
    }

    /// [`crate::Request::MediaCancel`].
    pub(crate) fn cancel_analysis(&mut self, job: &str) -> Result<(), ApiError> {
        self.jobs.reap(&self.book);
        if self.book.cancel(job) {
            Ok(())
        } else {
            Err(ApiError::new(
                ErrorCode::NotFound,
                format!("no job {job} is running"),
            ))
        }
    }
}

/// Everything found in `file`: the picture's part when it has one, then
/// the sound's.
fn analysis(
    dirs: &AppDirs,
    file: &str,
    threads: usize,
    cancel: &AtomicBool,
    said: &dyn Fn(&str, f32),
) -> Result<MediaAnalysis, Halt> {
    let info = media::probe(file).map_err(Halt::from)?;
    let path = Path::new(file);
    let mut found = MediaAnalysis {
        file: file.to_owned(),
        seconds: info.duration.unwrap_or_default(),
        ..MediaAnalysis::default()
    };
    if info.kind == media::FileKind::Video {
        said("picture", 0.0);
        let shots = Shots::of(dirs, path, threads, cancel, &mut |done| {
            said("picture", done)
        })?;
        (found.cuts, found.shots) = picture(&shots);
    }
    if info.audio.is_some() {
        said("sound", 0.0);
        let sound = Sound::of(dirs, path, None, cancel, &mut |done| said("sound", done))?;
        said("beats", 0.0);
        let beats = concat_speech::beats::analyse_file(path, None, cancel, |done| {
            said("beats", done);
        })?;
        found.sound = Some(SoundInfo {
            loudness: loudness(&sound.levels),
            loudness_per_second: LOUDNESS_PER_SECOND as u32,
            speech: sound
                .speech
                .iter()
                .map(|&(from, to)| Span { from, to })
                .collect(),
            tempo: beats.tempo,
            beats: beats
                .beats
                .iter()
                .map(|beat| BeatInfo {
                    time: beat.time,
                    downbeat: beat.downbeat,
                })
                .collect(),
        });
    }
    Ok(found)
}

/// The cuts and shots in the contract's words.
fn picture(shots: &Shots) -> (Vec<CutInfo>, Vec<ShotInfo>) {
    let cuts = shots
        .cuts
        .iter()
        .map(|cut| CutInfo {
            at: cut.at,
            kind: match cut.kind {
                Change::Cut => CutKind::Cut,
                Change::Fade => CutKind::Fade,
                Change::Dissolve => CutKind::Dissolve,
            },
            from: cut.span.0,
            to: cut.span.1,
        })
        .collect();
    let shots = shots
        .shots
        .iter()
        .map(|shot| ShotInfo {
            from: shot.from,
            to: shot.to,
            motion: shot.motion,
            camera: shot.camera,
            brightness: shot.brightness,
            sharpness: shot.sharpness,
        })
        .collect();
    (cuts, shots)
}

/// The loudest level in each slice, [`LOUDNESS_PER_SECOND`] a second.
fn loudness(levels: &[i8]) -> Vec<i8> {
    levels
        .chunks(LEVELS / LOUDNESS_PER_SECOND)
        .map(|slice| slice.iter().copied().max().unwrap_or(SILENT))
        .collect()
}

/// [`crate::Request::MediaFrame`]: one frame of a file, as it is.
pub(crate) fn frame(file: &str, time: f64, width: Option<u32>) -> Result<Picture, ApiError> {
    let time = instant(file, time)?;
    let width = width.unwrap_or(FRAME_WIDTH).clamp(16, FRAME_WIDTH_MOST) & !1;
    let frame = media::still_at(file, time, width).map_err(ApiError::failed)?;
    encode_picture(frame.width(), frame.height(), frame.pixels())
}

/// `time` as an instant `file` has a frame at. Past the end is refused:
/// the decoder would hand back the file's first frame, and a caller would
/// take it for the one it asked for.
pub(crate) fn instant(file: &str, time: f64) -> Result<f64, ApiError> {
    let info = media::probe(file).map_err(ApiError::failed)?;
    let Some(video) = &info.video else {
        return Err(ApiError::invalid(format!("{file} has no picture")));
    };
    if !(time.is_finite() && time >= 0.0) {
        return Err(ApiError::invalid("the time is a number of seconds from 0"));
    }
    // A still has the one frame, whenever it is asked for.
    if info.kind == media::FileKind::Image {
        return Ok(0.0);
    }
    let Some(seconds) = info.duration else {
        return Ok(time);
    };
    if time > seconds {
        return Err(ApiError::invalid(format!(
            "{time} s is past the end of {file}, which is {seconds} s long"
        )));
    }
    // The last frame starts a frame before the end; two leaves room for a
    // container that rounds its length up.
    Ok(time.min((seconds - 2.0 / video.frame_rate.max(1.0)).max(0.0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_footage::shots::{Cut, Shot};

    #[test]
    fn loudness_keeps_the_loudest_of_each_slice() {
        let mut levels = vec![-60; LEVELS];
        levels[10] = -6;
        levels.push(-20);
        assert_eq!(loudness(&levels), [-6, -60, -20]);
        assert!(loudness(&[]).is_empty());
    }

    #[test]
    fn cuts_and_shots_keep_their_times_and_kinds() {
        let (cuts, shots) = picture(&Shots {
            seconds: 4.0,
            cuts: vec![Cut {
                at: 2.0,
                kind: Change::Dissolve,
                span: (1.5, 2.5),
            }],
            shots: vec![
                Shot {
                    from: 0.0,
                    to: 2.0,
                    ..Shot::default()
                },
                Shot {
                    from: 2.0,
                    to: 4.0,
                    ..Shot::default()
                },
            ],
        });
        assert_eq!(cuts[0].kind, CutKind::Dissolve);
        assert_eq!((cuts[0].from, cuts[0].at, cuts[0].to), (1.5, 2.0, 2.5));
        assert_eq!((shots.len(), shots[1].from), (2, 2.0));
    }
}
