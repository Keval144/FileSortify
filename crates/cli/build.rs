//! Build script for embedding the Windows application icon into `filesortify.exe`.

fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icon.ico");
        let _ = res.compile();
    }
}
