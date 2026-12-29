use super::erosion::PERMUTATION;

// Two-dimensional simplex noise used by stock ClimateValues.
pub(in crate::game::climate) fn noise(x: f64, y: f64) -> f64 {
    let skew_factor = (3.0_f64.sqrt() - 1.0) / 2.0;
    let unskew_factor = (3.0 - 3.0_f64.sqrt()) / 6.0;
    let skew = (x + y) * skew_factor;
    let column = (x + skew).floor();
    let row = (y + skew).floor();
    let unskew = (column + row) * unskew_factor;
    let local_x = x - (column - unskew);
    let local_y = y - (row - unskew);
    let step_x = i32::from(local_x > local_y);
    let step_y = 1 - step_x;
    let column = column as i32;
    let row = row as i32;
    let sample = |dx: i32, dy: i32| {
        let shift = f64::from(dx + dy) * unskew_factor;
        let x = local_x - f64::from(dx) + shift;
        let y = local_y - f64::from(dy) + shift;
        let weight = (0.5 - x * x - y * y).max(0.0);
        let perm = |index: i32| i32::from(PERMUTATION[index.rem_euclid(256) as usize]);
        let gradients = [
            x + y, -x + y, x - y, -x - y, x, -x, x, -x, y, -y, y, -y,
        ];
        let direction = (perm(column + dx + perm(row + dy)) % 12) as usize;
        weight.powi(4) * gradients[direction]
    };
    70.0 * (sample(0, 0) + sample(step_x, step_y) + sample(1, 1))
}
