use frameline_frame::{
    ColorMatrix, ColorRange, Colorimetry, ControlRequest, ControlResponse, DmaBufWireMsg,
    GradeParams, Mailbox, PixelFormat, VideoInfo, VuiColorInfo,
};

#[test]
fn mailbox_latest_wins_and_rejects_stale_generation() {
    let mb = Mailbox::new();
    let g1 = mb.generation();
    assert!(mb.publish(g1, 10u32));
    assert!(mb.publish(g1, 20u32));
    assert_eq!(mb.dropped_overwrites(), 1);
    assert_eq!(mb.take(), Some(20));
    assert_eq!(mb.take(), None);

    assert!(mb.publish(g1, 30u32));
    let g2 = mb.advance_generation();
    assert!(g2 > g1);
    assert_eq!(mb.take(), None);
    assert!(!mb.publish(g1, 40u32));
    assert_eq!(mb.dropped_stale(), 1);
    assert!(mb.publish(g2, 50u32));
    assert_eq!(mb.take(), Some(50));
}

#[test]
fn colorimetry_from_vui_handles_hero13_bt709_full_and_legacy_yuvj() {
    let hero13 = Colorimetry::from_vui(VuiColorInfo {
        video_full_range_flag: true,
        colour_primaries: Some(1),
        transfer_characteristics: Some(1),
        matrix_coefficients: Some(1),
    });
    assert_eq!(hero13.range, ColorRange::Full);
    assert_eq!(hero13.matrix, ColorMatrix::Bt709);

    let yuvj = Colorimetry::from_vui(VuiColorInfo {
        video_full_range_flag: true,
        colour_primaries: None,
        transfer_characteristics: None,
        matrix_coefficients: Some(2),
    });
    assert_eq!(yuvj.range, ColorRange::Full);
    assert_eq!(yuvj.matrix, ColorMatrix::Bt601);
}

#[test]
fn grade_params_clamp_and_validate() {
    let mut g = GradeParams::default();
    g.zoom = 2.5;
    g.cas = 1.8;
    let clamped = g.validated().expect("valid clamping");
    assert!((clamped.zoom - 1.4).abs() < 1e-6);
    assert!((clamped.cas - 1.0).abs() < 1e-6);

    let mut bad = GradeParams::default();
    bad.rotate_deg = 45;
    assert!(bad.validated().is_err());
}

#[test]
fn video_info_and_dmabuf_wire_sizes() {
    assert_eq!(VideoInfo::default_nv12_1080p().frame_bytes(), 3_110_400);
    assert_eq!(VideoInfo::default_bgrx_1080p().frame_bytes(), 8_294_400);
    assert_eq!(PixelFormat::Yuy2.packed_size(1920, 1080), 4_147_200);
    assert_eq!(std::mem::size_of::<DmaBufWireMsg>(), 48);

    let msg = DmaBufWireMsg {
        magic: DmaBufWireMsg::MAGIC,
        version: DmaBufWireMsg::VERSION,
        width: 1920,
        height: 1080,
        drm_format: PixelFormat::Bgrx.drm_fourcc(),
        stride: 7680,
        offset: 0,
        flags: 0,
        modifier: 0,
        seq: 42,
    };
    let roundtrip = DmaBufWireMsg::from_ne_bytes(msg.to_ne_bytes());
    assert_eq!(roundtrip, msg);
}

#[test]
fn ipc_json_roundtrip() {
    let req = ControlRequest::SetGrade {
        params: GradeParams::default(),
    };
    let s = serde_json::to_string(&req).unwrap();
    let parsed: ControlRequest = serde_json::from_str(&s).unwrap();
    assert_eq!(parsed, req);

    let resp = ControlResponse::Ack {
        message: "ok".into(),
    };
    let rs = serde_json::to_string(&resp).unwrap();
    let rparsed: ControlResponse = serde_json::from_str(&rs).unwrap();
    assert_eq!(rparsed, resp);
}
