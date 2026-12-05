fn main() {
    if !nih_plug::wrapper::standalone::nih_export_standalone::<nord_vst3::NordPiano>() {
        std::process::exit(1);
    }
}
