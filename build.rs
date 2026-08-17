use std::env;

fn main() {
    // re-export ffmpeg-sys-the-third features
    // https://github.com/FFmpeg/FFmpeg/blob/master/doc/APIchanges
    for (name, _value) in env::vars() {
        if name.starts_with("DEP_FFMPEG_") && !name.starts_with("DEP_FFMPEG_CHECK_") {
            let feature_name = name["DEP_FFMPEG_".len()..name.len()].to_lowercase();
            println!(r#"cargo::rustc-cfg=feature="{feature_name}""#);
        }
    }

    // Declare the dynamic (non-Cargo.toml) features referenced by `#[cfg(feature = ...)]`
    // across the library and integration tests as expected values for check-cfg.
    // Without this, `cargo::rustc-cfg` only silences the lib target, and integration
    // test targets still emit `unexpected_cfgs` warnings.
    let expected = [
        "ff_api_avio_write_nonconst",
        "avcodec_version_greater_than_54_24",
        "avcodec_version_greater_than_59_24",
        "avcodec_version_greater_than_61_13",
        "avformat_version_greater_than_60_19",
        "avformat_version_greater_than_60_22",
        "avutil_version_greater_than_57_24",
        "avutil_version_greater_than_57_30",
        "avutil_version_greater_than_58_22",
    ];
    for feature in expected {
        println!(r#"cargo::rustc-check-cfg=cfg(feature, values("{feature}"))"#);
    }
}
