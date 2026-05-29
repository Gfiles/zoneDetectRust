fn main() {
    if cfg!(target_os = "windows") {
        let mut res = winres::WindowsResource::new();
        res.set_icon("icon.ico")
            .set_language(0x0409)
            .set("FileVersion", "2026.5.20")
            .set("ProductVersion", "2026.5.20")
            .set("FileDescription", "Webcam Feed Zone Detector - Motion detection within a configurable zone on live webcam feed with OSC output")
            .set("CompanyName", "Gavin Goncalves")
            .set("LegalCopyright", "Gavin Goncalves")
            .set("OriginalFilename", "zoneDetect.exe")
            .set("ProductName", "zoneDetect")
            .set("InternalName", "zoneDetect");
        res.compile().unwrap();
    }
}
