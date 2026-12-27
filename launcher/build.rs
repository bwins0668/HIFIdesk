fn main() {
    #[cfg(windows)]
    {
        let mut res = tauri_winres::WindowsResource::new();
        let icon_path = "../src-tauri/icons/icon.ico";
        if std::path::Path::new(icon_path).exists() {
            res.set_icon(icon_path);
        }
        res.set("ProductName", "HiResDesk Portable");
        res.set("FileDescription", "HiResDesk — 高解析无损音乐桌面客户端 (绿色便携版)");
        res.set("CompanyName", "HiResDesk");
        res.set("FileVersion", "1.0.0.0");
        res.set("ProductVersion", "1.0.0.0");
        let _ = res.compile();
    }
}
