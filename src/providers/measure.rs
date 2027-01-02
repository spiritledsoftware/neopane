//! Shared geometry helpers for the built-in providers' layout reports: the
//! least-squares chrome fit and the line-extent scan.

/// How much the shares along an axis must differ, the largest less the
/// smallest, for measured cells to tell the chrome or the outer extent.
pub(crate) const SPREAD: f64 = 0.25;

/// Fits `cells = share * outer - chrome` by least squares, from `points`,
/// each pane's share of its tab and its cells along one axis: `(outer,
/// chrome)`, unrounded. None for fewer than two points, shares that don't
/// differ by [`SPREAD`], or a fit that can't be told.
pub(crate) fn least_squares(points: &[(f64, f64)]) -> Option<(f64, f64)> {
    if points.len() < 2 {
        return None;
    }
    let min_share = points.iter().map(|(s, _)| *s).fold(f64::INFINITY, f64::min);
    let max_share = points
        .iter()
        .map(|(s, _)| *s)
        .fold(f64::NEG_INFINITY, f64::max);
    if max_share - min_share < SPREAD {
        return None;
    }
    let n = points.len() as f64;
    let mean_share = points.iter().map(|(s, _)| s).sum::<f64>() / n;
    let mean_cells = points.iter().map(|(_, c)| c).sum::<f64>() / n;
    let (mut covariance, mut variance) = (0.0, 0.0);
    for (s, c) in points {
        covariance += (s - mean_share) * (c - mean_cells);
        variance += (s - mean_share).powi(2);
    }
    if !variance.is_finite() || variance <= 0.0 {
        return None;
    }
    let outer = covariance / variance;
    Some((outer, outer * mean_share - mean_cells))
}

/// A tab's outer extent along `axis`, from its panes `panes`, each with its
/// `rect` as fractions of the tab: a line through the middle of a pane
/// `rect` across the tab, summing the `cells` and `chrome` of each pane it
/// crosses. Of the lines whose panes all have cells, the one crossing the
/// fewest. None if there's none.
pub(crate) fn line_extent<T>(
    panes: &[T],
    rect: impl Fn(&T) -> [f64; 4],
    axis: usize,
    cells: impl Fn(&T) -> Option<u32>,
    chrome: u32,
) -> Option<f64> {
    let across = 1 - axis;
    let mut best: Option<(usize, f64)> = None;
    for pane in panes {
        let r = rect(pane);
        let line = r[across] + r[2 + across] / 2.0;
        let crossed: Vec<&T> = panes
            .iter()
            .filter(|other| {
                let r = rect(other);
                r[across] <= line && line < r[across] + r[2 + across]
            })
            .collect();
        if crossed.is_empty() {
            continue;
        }
        let sum: Option<f64> = crossed
            .iter()
            .map(|other| cells(other).map(|c| f64::from(c) + f64::from(chrome)))
            .sum();
        if let Some(sum) = sum
            && best.is_none_or(|(n, _)| crossed.len() < n)
        {
            best = Some((crossed.len(), sum));
        }
    }
    best.map(|(_, sum)| sum)
}
