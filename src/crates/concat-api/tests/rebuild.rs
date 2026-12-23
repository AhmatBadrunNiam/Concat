// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! A video taken apart and an edit held against it, through the API as a
//! caller rebuilding a video goes: analyse the file, look at its frames,
//! put something on the timeline, compare.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use concat_api::{Api, AppDirs, ErrorCode, Request, Response};
use concat_core::frame::Frame;
use concat_core::time::FrameRate;
use concat_media::{EncodeOptions, Encoder, FrameSink, RateMode, VideoCodec};
use serde_json::{Value, json};

const WIDTH: u32 = 320;
const HEIGHT: u32 = 180;

/// A picture with edges all over it, a different one for each `seed`.
fn place(seed: u32) -> Frame {
    let mut frame = Frame::black(WIDTH, HEIGHT);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let tile = (x / 20).wrapping_mul(7919) ^ (y / 20).wrapping_mul(104_729) ^ seed;
            let [_, r, g, b] = tile.wrapping_mul(2_654_435_761).to_be_bytes();
            frame.set_pixel(x, y, [r, g, b, 255]);
        }
    }
    frame
}

/// Two shots of a second and a half each, at thirty a second, no sound.
fn two_shots(path: &Path) {
    let options = EncodeOptions {
        codec: VideoCodec::ProRes4444,
        preset: "medium".to_owned(),
        crf: 0,
        rate_mode: RateMode::Vbr,
        bitrate_kbps: 0,
        ten_bit: true,
        color_range: concat_media::ColorRange::Limited,
        hardware: false,
        threads: 0,
        software_only: true,
    };
    let mut encoder =
        Encoder::create(path, WIDTH, HEIGHT, FrameRate::THIRTY, &options).expect("starts");
    for shot in [place(1), place(99)] {
        for _ in 0..45 {
            encoder.write_frame(&shot).expect("writes");
        }
    }
    encoder.finish().expect("finishes");
}

fn ask(api: &mut Api, request: Value) -> Result<Value, ErrorCode> {
    let request: Request = serde_json::from_value(request).expect("a request");
    match api.dispatch(request) {
        Response::Result(reply) => Ok(serde_json::to_value(reply).expect("writes")),
        Response::Error(error) => Err(error.code),
    }
}

#[test]
fn a_video_is_taken_apart_and_an_edit_is_held_against_it() {
    let scratch = tempfile::tempdir().expect("scratch");
    let mut api = Api::with_dirs(AppDirs::under(scratch.path()), Arc::new(|_| {}));
    let file = scratch.path().join("reference.mov");
    two_shots(&file);
    let file = file.to_string_lossy().into_owned();

    let started = ask(&mut api, json!({ "method": "media.analyze", "file": file })).expect("runs");
    let status = json!({ "method": "export.status", "job": started["job"] });
    let begun = Instant::now();
    let done = loop {
        let now = ask(&mut api, status.clone()).expect("known");
        if now["state"] != "running" {
            break now;
        }
        assert!(begun.elapsed() < Duration::from_secs(60), "{now}");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(done["state"], "done", "{done}");
    let found = &done["result"];
    assert_eq!(found["cuts"].as_array().map(Vec::len), Some(1), "{found}");
    assert_eq!(found["cuts"][0]["kind"], "cut");
    let at = found["cuts"][0]["at"].as_f64().expect("a time");
    assert!((at - 1.5).abs() < 0.05, "{at}");
    assert_eq!(found["shots"].as_array().map(Vec::len), Some(2));
    assert!(found.get("sound").is_none(), "it has no sound");

    let frame =
        |time: f64| json!({ "method": "media.frame", "file": file, "time": time, "width": 160 });
    let still = ask(&mut api, frame(2.0)).expect("a frame");
    assert_eq!(
        (&still["width"], &still["height"]),
        (&json!(160), &json!(90))
    );
    // The very end is the last frame, and past it is refused rather than
    // answered with the first.
    assert_eq!(ask(&mut api, frame(3.0)).expect("a frame"), still);
    assert_ne!(ask(&mut api, frame(0.0)).expect("a frame"), still);
    assert_eq!(ask(&mut api, frame(9.0)), Err(ErrorCode::Invalid));

    ask(
        &mut api,
        json!({
            "method": "project.create",
            "location": scratch.path().to_string_lossy(),
            "name": "Rebuilt",
            "video": { "width": WIDTH, "height": HEIGHT, "rateNum": 30, "rateDen": 1 },
        }),
    )
    .expect("made");
    let path = scratch
        .path()
        .join("Rebuilt")
        .to_string_lossy()
        .into_owned();
    let compare = json!({
        "method": "preview.compare", "path": path, "file": file, "times": [0.5, 2.0], "height": 90,
    });
    let alike = |answer: &Value| answer["similarity"].as_f64().expect("a number");
    let empty = ask(&mut api, compare.clone()).expect("compares");
    assert!(alike(&empty) < 0.3, "nothing is there: {}", alike(&empty));

    let imported = ask(
        &mut api,
        json!({ "method": "media.import", "path": path, "file": file }),
    )
    .expect("imports");
    ask(
        &mut api,
        json!({
            "method": "edit.apply",
            "path": path,
            "command": {
                "op": "addClipsInSequence",
                "mediaIds": [imported["createdId"]],
                "start": 0.0,
            },
        }),
    )
    .expect("placed");
    let same = ask(&mut api, compare).expect("compares");
    assert!(alike(&same) > 0.9, "the same video: {}", alike(&same));
    assert_eq!(same["moments"].as_array().map(Vec::len), Some(2));
    // Two columns of 160, three rows of 90.
    assert_eq!(
        (&same["picture"]["width"], &same["picture"]["height"]),
        (&json!(320), &json!(270))
    );
    // Held against the other shot, it is not.
    let shifted = json!({
        "method": "preview.compare", "path": path, "file": file, "times": [0.5], "offset": 1.5,
    });
    let other = ask(&mut api, shifted).expect("compares");
    assert!(alike(&other) < 0.5, "{}", alike(&other));

    let none = json!({ "method": "preview.compare", "path": path, "file": file, "times": [] });
    assert_eq!(ask(&mut api, none), Err(ErrorCode::Invalid));
    assert_eq!(
        ask(&mut api, json!({ "method": "media.cancel", "job": "j99" })),
        Err(ErrorCode::NotFound)
    );
}
