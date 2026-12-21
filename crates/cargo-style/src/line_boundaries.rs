/// Characters where Python `str.splitlines` ends a line.
pub(crate) const LINE_BOUNDARIES: &[(u32, u32)] = &[
    (0x000A, 0x000D),
    (0x001C, 0x001E),
    (0x0085, 0x0085),
    (0x2028, 0x2029),
];
