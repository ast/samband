// libcodec2 is LGPL-2.1 and is linked dynamically from the system.
fn main() {
    pkg_config::probe_library("codec2").expect("libcodec2 not found (enter the dev shell: direnv allow)");
}
