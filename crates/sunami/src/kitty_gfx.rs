use base64::{Engine as _, engine::general_purpose::STANDARD};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacementRect {
    pub col: u16,
    pub row: u16,
    pub cols: u16,
    pub rows: u16,
    pub img_w: u32,
    pub img_h: u32,
    pub crop_h: u32,
    pub img_id: u32,
    pub placement_id: u32,
}

/// Transmits a POSIX SHM frame (`t=s,f=32`) and places a non-reflowing cropped slice (`h=`, `r=`).
pub fn encode_shm_transmit_and_place(shm_name: &str, rect: PlacementRect) -> String {
    let b64 = STANDARD.encode(shm_name.as_bytes());
    let crop_h = rect.crop_h.min(rect.img_h).max(1);
    format!(
        "\x1b[{};{}H\x1b_Ga=T,f=32,t=s,s={},v={},x=0,y=0,w={},h={},c={},r={},i={},p={},C=1,q=2;{}\x1b\\",
        rect.row + 1,
        rect.col + 1,
        rect.img_w,
        rect.img_h,
        rect.img_w,
        crop_h,
        rect.cols,
        rect.rows,
        rect.img_id,
        rect.placement_id,
        b64
    )
}

/// Re-places an already uploaded image ID with updated Prompt Buffer crop without re-reading SHM.
pub fn encode_replace_crop(rect: PlacementRect) -> String {
    let crop_h = rect.crop_h.min(rect.img_h).max(1);
    format!(
        "\x1b[{};{}H\x1b_Ga=p,x=0,y=0,w={},h={},c={},r={},i={},p={},C=1,q=2\x1b\\",
        rect.row + 1,
        rect.col + 1,
        rect.img_w,
        crop_h,
        rect.cols,
        rect.rows,
        rect.img_id,
        rect.placement_id,
    )
}

pub fn encode_delete_placement(img_id: u32, placement_id: u32) -> String {
    format!("\x1b_Ga=d,d=i,i={img_id},p={placement_id},q=2\x1b\\")
}

pub fn encode_osc52_copy(text: &str) -> String {
    let b64 = STANDARD.encode(text.as_bytes());
    format!("\x1b]52;c;{b64}\x07")
}
