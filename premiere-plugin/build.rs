fn main() {
    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set("ProductName", "Ars for Premiere Pro")
            .set(
                "FileDescription",
                "Ars native MKV/WebM importer and GPU-accelerated Ars Render exporter for Premiere Pro & Media Encoder",
            )
            .set("LegalCopyright", "Copyright (c) Ars Contributors");
        res.compile()
            .expect("failed to compile Windows version resource");
    }
}
