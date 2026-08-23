fn main() {
    #[cfg(windows)]
    {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/dohpilot.ico");
        resource.compile().expect("failed to embed DoHPilot icon");
    }
}
