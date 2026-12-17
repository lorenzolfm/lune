const WIDTH_MAX: u16 = 48;

const BORDERS: u16 = 2;

const PADDING: usize = 2;

pub const LINE_MAX: usize = WIDTH_MAX as usize - BORDERS as usize - PADDING;

const _: () = assert!(LINE_MAX > 0, "a toast's line holds some words");
