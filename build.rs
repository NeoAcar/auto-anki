fn main() {
    // Generate the Windows resource with the same mark used by the UI and tray.
    let icon_path = std::path::Path::new("icons/icon.ico");
    if !icon_path.exists() {
        std::fs::create_dir_all("icons").unwrap();
        image::RgbaImage::from_fn(32, 32, |x, y| {
            let inside = (3..29).contains(&x) && (3..29).contains(&y);
            let mark = (12..20).contains(&x) && (8..24).contains(&y)
                || (8..24).contains(&x) && (12..20).contains(&y);
            image::Rgba(if mark {
                [24, 36, 56, 255]
            } else if inside {
                [169, 198, 250, 255]
            } else {
                [0; 4]
            })
        })
        .save(icon_path)
        .unwrap();
    }
    tauri_build::build();
}
