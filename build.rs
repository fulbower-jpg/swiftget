fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        if std::path::Path::new("app.ico").exists() {
            res.set_icon("app.ico");
        }
        if std::path::Path::new("app.manifest").exists() {
            res.set_manifest_file("app.manifest");
        }
        let _ = res.compile();
    }
}
