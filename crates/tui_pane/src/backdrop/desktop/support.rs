/// The reason `cell_index` cannot return a cell coordinate.
#[derive(Debug)]
pub(super) enum CellIndexFailure {
    /// The coordinate is infinite or NaN.
    NonFiniteCoordinate,
}

/// Convert a distance in cells to the nearest whole cell index.
///
/// The window server reports distances in points as floating-point values.
/// A character cell spans one font advance.
/// The distance rarely contains a whole number of cells.
/// `cell_index` rounds the quotient so that a drag within the same
/// rounded cell leaves the drawing unchanged.
#[allow(
    clippy::cast_possible_truncation,
    reason = "rounding points to whole cells is what this converts, and \
              a float too large to be a cell index saturates to one no \
              display can hold, which the bounds check rejects"
)]
pub(super) const fn cell_index(cells: f64) -> Result<i32, CellIndexFailure> {
    if !cells.is_finite() {
        return Err(CellIndexFailure::NonFiniteCoordinate);
    }
    Ok(cells.round() as i32)
}
