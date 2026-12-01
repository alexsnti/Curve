//! Prints what rawler knows about a RAW's colorimetry.
fn main() {
    let p = std::env::args().nth(1).expect("RAW path");
    let raw = rawler::decode_file(&p).expect("decode");
    println!("model : {} {}", raw.camera.make, raw.camera.model);
    println!("photometric : {:?}", raw.photometric);
    println!("wb_coeffs : {:?}", raw.wb_coeffs);
    println!("cam_to_xyz_normalized : {:?}", raw.cam_to_xyz_normalized());
    println!("black : {:?} white : {:?}", raw.blacklevel, raw.whitelevel);
}
