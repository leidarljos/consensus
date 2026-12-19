//! The settle's fixed point in closed form, and the social power it implies.
//!
//! The step is `x(t+1) = L W x(t) + (I - L) x0` with `L = diag(s)`, and its
//! limit is `x* = P x0` for a row-stochastic `P` (derive/sympy/fj.py checks
//! that `P 1 = 1`), so the shares are a weighted vote. Voter i's ballot
//! counts with weight `c_i = (1/n) sum_k P_ki`, its social power (Friedkin
//! 1991, doi:10.1086/229694; Proskurnikov and Tempo 2017,
//! doi:10.1016/j.arcontrol.2017.03.002).
//!
//! A closed group of the trust graph whose voters all listen fully
//! (`s_i = 1`) is a DeGroot class; an aperiodic class converges to the
//! average its stationary distribution weighs (Berger,
//! doi:10.1080/01621459.1981.10477662). Voters outside it settle by the
//! linear system `(I - L W)` restricted to them, which is nonsingular there.
//! Both are solved by folding one voter at a time into the rest, which takes
//! `1 - a_ii` as the sum of what leaves voter i rather than as a difference
//! (Grassmann, Taksar and Heyman, doi:10.1287/opre.33.5.1107). No step
//! subtracts, so a voter that keeps only a sliver of its ballot costs the
//! solve no digits, and every row of `P` sums to one to rounding.
//! A periodic class can cycle for ever unless its members start in agreement;
//! the solve refuses any periodic class, since it does not see the ballots.

/// Why a fixed point could not be read off.
#[derive(Debug, Clone, PartialEq)]
pub enum Unsettled {
    /// A closed group of fully listening voters cycles with this period, so
    /// the iteration can oscillate for ever (Berger 1981).
    Periodic { members: Vec<usize>, period: usize },
    /// A voter outside every class that the arithmetic sees no way out of:
    /// what leaves it sums to this.
    Singular(f64),
}

/// `P` with `x* = P x0`, row by row, for row-stochastic `w` and
/// susceptibilities `s` in `[0, 1]`.
///
/// # Errors
///
/// A periodic DeGroot class, or a numerically singular system.
pub fn fixed_point(w: &[Vec<f64>], s: &[f64]) -> Result<Vec<Vec<f64>>, Unsettled> {
    let n = w.len();
    if s.len() != n {
        return Err(Unsettled::Singular(0.0));
    }
    for (row, &si) in w.iter().zip(s) {
        if row.len() != n {
            return Err(Unsettled::Singular(0.0));
        }
        if !si.is_finite() || !(0.0..=1.0).contains(&si) {
            return Err(Unsettled::Singular(si));
        }
        for &wt in row {
            if !wt.is_finite() || wt < 0.0 {
                return Err(Unsettled::Singular(wt));
            }
        }
    }
    let a: Vec<Vec<f64>> = (0..n)
        .map(|i| w[i].iter().map(|x| s[i] * x).collect())
        .collect();
    let classes = closed_listening_classes(&a, s);
    let mut in_class = vec![usize::MAX; n];
    for (k, class) in classes.iter().enumerate() {
        for &i in class {
            in_class[i] = k;
        }
    }
    let mut p = vec![vec![0.0; n]; n];
    for class in &classes {
        let period = period_of(&a, class);
        if period > 1 {
            return Err(Unsettled::Periodic {
                members: class.clone(),
                period,
            });
        }
        let pi = stationary(w, class)?;
        for &i in class {
            for (&j, &pj) in class.iter().zip(&pi) {
                p[i][j] = pj;
            }
        }
    }
    // A walk from voter i steps to j with probability a_ij, stops on its own
    // ballot with 1 - s_i, and stops on a class's average once it enters
    // the class; P_R says where it stops. `to` holds the steps within the
    // rest (flat m x m), `stop` the stopping mass by column of P (flat m x n).
    let rest: Vec<usize> = (0..n).filter(|&i| in_class[i] == usize::MAX).collect();
    let m = rest.len();
    if m == 0 {
        return Ok(p);
    }
    let mut to = vec![0.0; m * m];
    let mut stop = vec![0.0; m * n];
    for (ri, &i) in rest.iter().enumerate() {
        let to_row = &mut to[ri * m..(ri + 1) * m];
        let a_i = &a[i];
        for (rj, &j) in rest.iter().enumerate() {
            to_row[rj] = a_i[j];
        }
        let stop_row = &mut stop[ri * n..(ri + 1) * n];
        stop_row[i] = 1.0 - s[i];
        for (k, &aik) in a_i.iter().enumerate() {
            if in_class[k] != usize::MAX && aik > 0.0 {
                for (x, &pkj) in stop_row.iter_mut().zip(&p[k]) {
                    *x += aik * pkj;
                }
            }
        }
    }
    let mut out = vec![0.0; m];
    let mut nz_to: Vec<(usize, f64)> = Vec::with_capacity(m);
    let mut nz_stop: Vec<(usize, f64)> = Vec::with_capacity(n);
    for r in 0..m {
        let to_r_start = r * m;
        let stop_r_start = r * n;
        let rem_to = m - (r + 1);
        nz_to.clear();
        let mut out_r = 0.0;
        for (off, &v) in to[to_r_start + r + 1..to_r_start + m].iter().enumerate() {
            if v != 0.0 {
                out_r += v;
                nz_to.push((r + 1 + off, v));
            }
        }
        nz_stop.clear();
        for (j, &v) in stop[stop_r_start..stop_r_start + n].iter().enumerate() {
            if v != 0.0 {
                out_r += v;
                nz_stop.push((j, v));
            }
        }
        out[r] = out_r;
        if !out_r.is_finite() || out_r <= 0.0 {
            return Err(Unsettled::Singular(out_r));
        }
        let sparse_to = nz_to.len() * 4 < rem_to;
        let sparse_stop = nz_stop.len() * 4 < n;
        let (to_head, to_tail) = to.split_at_mut((r + 1) * m);
        let to_pivot = &to_head[to_r_start..to_r_start + m];
        let (stop_head, stop_tail) = stop.split_at_mut((r + 1) * n);
        let stop_pivot = &stop_head[stop_r_start..stop_r_start + n];
        for idx in 0..(m - (r + 1)) {
            let to_i = &mut to_tail[idx * m..(idx + 1) * m];
            let f = to_i[r] / out_r;
            if f == 0.0 {
                continue;
            }
            if !f.is_finite() {
                return Err(Unsettled::Singular(out_r));
            }
            if sparse_to {
                for &(c, y) in &nz_to {
                    to_i[c] += f * y;
                }
            } else {
                for (x, &y) in to_i[r + 1..].iter_mut().zip(&to_pivot[r + 1..]) {
                    *x += f * y;
                }
            }
            let stop_i = &mut stop_tail[idx * n..(idx + 1) * n];
            if sparse_stop {
                for &(j, y) in &nz_stop {
                    stop_i[j] += f * y;
                }
            } else {
                for (x, &y) in stop_i.iter_mut().zip(stop_pivot) {
                    *x += f * y;
                }
            }
        }
    }
    for r in (0..m).rev() {
        let mut row = stop[r * n..(r + 1) * n].to_vec();
        let to_row = &to[r * m..(r + 1) * m];
        for c in r + 1..m {
            let w_rc = to_row[c];
            if w_rc == 0.0 {
                continue;
            }
            for (x, &y) in row.iter_mut().zip(&p[rest[c]]) {
                *x += w_rc * y;
            }
        }
        let inv_out = out[r];
        for x in &mut row {
            *x /= inv_out;
            if !x.is_finite() {
                return Err(Unsettled::Singular(inv_out));
            }
        }
        p[rest[r]] = row;
    }
    Ok(p)
}

/// The social power of each voter: `c = (1/n) P^T 1`, summing to one.
#[must_use]
pub fn social_power(p: &[Vec<f64>]) -> Vec<f64> {
    let n = p.len();
    if n == 0 {
        return Vec::new();
    }
    let mut c = vec![0.0; n];
    for row in p {
        for (ci, &v) in c.iter_mut().zip(row) {
            *ci += v;
        }
    }
    let inv_n = n as f64;
    for ci in &mut c {
        *ci /= inv_n;
    }
    c
}

/// How many equal voters the social power is worth: `1 / sum c_i^2`, the
/// inverse Herfindahl index. `n` when every voter has the same power, one
/// when one voter has it all. A crowd is wise only while this grows with
/// the crowd (Golub and Jackson, doi:10.1257/mic.2.1.112).
#[must_use]
pub fn effective_voters(c: &[f64]) -> f64 {
    let s: f64 = c.iter().map(|x| x * x).sum();
    if s.is_finite() && s > 0.0 {
        1.0 / s
    } else {
        0.0
    }
}

/// The strongly connected groups of `a`'s graph that no edge leaves and in
/// which every voter listens fully: the DeGroot classes. Computed in O(V + E)
/// via iterative Tarjan's SCC (Tarjan 1972, doi:10.1137/0201010) over the
/// voters that listen fully, then checked for no outgoing edges.
fn closed_listening_classes(a: &[Vec<f64>], s: &[f64]) -> Vec<Vec<usize>> {
    let n = a.len();
    let listening: Vec<usize> = (0..n).filter(|&i| s[i] >= 1.0).collect();
    let l = listening.len();
    if l == 0 {
        return Vec::new();
    }
    // Iterative Tarjan's SCC over `0..l`.
    let mut index = vec![usize::MAX; l];
    let mut lowlink = vec![0usize; l];
    let mut on_stack = vec![false; l];
    let mut tarjan_stack: Vec<usize> = Vec::with_capacity(l);
    let mut call_stack: Vec<(usize, usize)> = Vec::with_capacity(l);
    let mut next_index = 0usize;
    let mut comp = vec![usize::MAX; n];
    let mut comp_id = 0usize;
    let mut out = Vec::new();

    for start in 0..l {
        if index[start] != usize::MAX {
            continue;
        }
        index[start] = next_index;
        lowlink[start] = next_index;
        next_index += 1;
        tarjan_stack.push(start);
        on_stack[start] = true;
        call_stack.push((start, 0));

        while let Some((x, y_cursor)) = call_stack.last_mut() {
            let u = *x;
            let a_u = &a[listening[u]];
            let mut descended = false;
            while *y_cursor < l {
                let v = *y_cursor;
                *y_cursor += 1;
                let w_uv = a_u[listening[v]];
                if !w_uv.is_finite() || w_uv <= 0.0 {
                    continue;
                }
                if index[v] == usize::MAX {
                    index[v] = next_index;
                    lowlink[v] = next_index;
                    next_index += 1;
                    tarjan_stack.push(v);
                    on_stack[v] = true;
                    call_stack.push((v, 0));
                    descended = true;
                    break;
                } else if on_stack[v] && index[v] < lowlink[u] {
                    lowlink[u] = index[v];
                }
            }
            if descended {
                continue;
            }
            call_stack.pop();
            if let Some(&(parent, _)) = call_stack.last() {
                if lowlink[u] < lowlink[parent] {
                    lowlink[parent] = lowlink[u];
                }
            }
            if lowlink[u] == index[u] {
                let id = comp_id;
                comp_id += 1;
                let mut class = Vec::new();
                while let Some(w) = tarjan_stack.pop() {
                    on_stack[w] = false;
                    let orig = listening[w];
                    comp[orig] = id;
                    class.push(orig);
                    if w == u {
                        break;
                    }
                }
                let closed = class.iter().all(|&orig| {
                    a[orig]
                        .iter()
                        .enumerate()
                        .all(|(v, &wt)| wt == 0.0 || comp[v] == id)
                });
                if closed {
                    class.sort_unstable();
                    out.push(class);
                }
            }
        }
    }
    out.sort_unstable_by_key(|c| c[0]);
    out
}

/// The period of a strongly connected class: the gcd, over its edges
/// `u -> v`, of `level(u) + 1 - level(v)` for breadth-first levels.
fn period_of(a: &[Vec<f64>], class: &[usize]) -> usize {
    fn gcd(mut a: usize, mut b: usize) -> usize {
        while b != 0 {
            let r = a % b;
            a = b;
            b = r;
        }
        a
    }
    if class.is_empty() {
        return 1;
    }
    // Any self-loop in a strongly connected class fixes period = 1 immediately.
    if class.iter().any(|&u| a[u][u] > 0.0) {
        return 1;
    }
    let n = a.len();
    let mut level = vec![usize::MAX; n];
    let start = class[0];
    level[start] = 0;
    let mut queue = std::collections::VecDeque::from([start]);
    while let Some(u) = queue.pop_front() {
        let a_u = &a[u];
        for &v in class {
            if a_u[v] > 0.0 && level[v] == usize::MAX {
                level[v] = level[u] + 1;
                queue.push_back(v);
            }
        }
    }
    let mut g = 0usize;
    for &u in class {
        let a_u = &a[u];
        let lu = level[u] + 1;
        for &v in class {
            if a_u[v] > 0.0 {
                g = gcd(g, lu.abs_diff(level[v]));
                if g == 1 {
                    return 1;
                }
            }
        }
    }
    g.max(1)
}

/// The stationary distribution of `w` restricted to a closed class,
/// `pi W_CC = pi` with `sum pi = 1`: fold the last voter into the others
/// until one is left, then read `pi` back up from it.
fn stationary(w: &[Vec<f64>], class: &[usize]) -> Result<Vec<f64>, Unsettled> {
    let m = class.len();
    if m == 1 {
        return Ok(vec![1.0]);
    }
    // Fast path for rank-1 / identical-row trust classes (e.g. calibrated
    // rows with earned self-trust): when every row restricted to `class`
    // matches row 0, the normalized row IS the unique stationary distribution.
    let r0 = &w[class[0]];
    let mut identical = true;
    for &i in &class[1..] {
        let ri = &w[i];
        if !class.iter().all(|&j| ri[j] == r0[j]) {
            identical = false;
            break;
        }
    }
    if identical {
        let mut pi: Vec<f64> = class.iter().map(|&j| r0[j]).collect();
        let total: f64 = pi.iter().sum();
        if total.is_finite() && total > 0.0 {
            for x in &mut pi {
                *x /= total;
            }
            return Ok(pi);
        }
    }
    let mut t = vec![0.0; m * m];
    for (ci, &i) in class.iter().enumerate() {
        let wi = &w[i];
        let dst = &mut t[ci * m..(ci + 1) * m];
        for (cj, &j) in class.iter().enumerate() {
            dst[cj] = wi[j];
        }
    }
    let mut nz: Vec<(usize, f64)> = Vec::with_capacity(m);
    for k in (1..m).rev() {
        let (head, tail) = t.split_at_mut(k * m);
        let tail_row = &tail[..k];
        nz.clear();
        let mut out = 0.0;
        for (j, &v) in tail_row.iter().enumerate() {
            if v != 0.0 {
                out += v;
                nz.push((j, v));
            }
        }
        if !out.is_finite() || out <= 0.0 {
            return Err(Unsettled::Singular(out));
        }
        let sparse = nz.len() * 4 < k;
        for i in 0..k {
            let row = &mut head[i * m..(i + 1) * m];
            let f = row[k] / out;
            if !f.is_finite() {
                return Err(Unsettled::Singular(out));
            }
            row[k] = f;
            if f == 0.0 {
                continue;
            }
            if sparse {
                for &(j, y) in &nz {
                    row[j] += f * y;
                }
            } else {
                for (x, &y) in row[..k].iter_mut().zip(tail_row) {
                    *x += f * y;
                }
            }
        }
    }
    let mut pi = vec![0.0; m];
    pi[0] = 1.0;
    for i in 0..m {
        let pii = pi[i];
        if pii == 0.0 {
            continue;
        }
        let row = &t[i * m..(i + 1) * m];
        for j in (i + 1)..m {
            pi[j] += pii * row[j];
        }
    }
    let total: f64 = pi.iter().sum();
    if !total.is_finite() || total <= 0.0 {
        return Err(Unsettled::Singular(total));
    }
    for x in &mut pi {
        *x /= total;
    }
    Ok(pi)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iterate(w: &[Vec<f64>], s: &[f64], x0: &[f64], rounds: usize) -> Vec<f64> {
        let mut x = x0.to_vec();
        for _ in 0..rounds {
            x = (0..x.len())
                .map(|i| {
                    s[i] * w[i].iter().zip(&x).map(|(a, b)| a * b).sum::<f64>()
                        + (1.0 - s[i]) * x0[i]
                })
                .collect();
        }
        x
    }

    #[test]
    fn the_closed_form_is_the_limit_of_the_step() {
        let w = vec![
            vec![0.5, 0.3, 0.2],
            vec![0.1, 0.6, 0.3],
            vec![0.4, 0.4, 0.2],
        ];
        for s in [
            vec![0.3, 0.7, 0.9],
            vec![1.0, 1.0, 1.0],
            vec![1.0, 0.5, 1.0],
        ] {
            let p = fixed_point(&w, &s).unwrap();
            for row in &p {
                assert!((row.iter().sum::<f64>() - 1.0).abs() < 1e-12, "{row:?}");
            }
            let x0 = [1.0, 0.0, 0.25];
            let limit = iterate(&w, &s, &x0, 4000);
            for i in 0..3 {
                let closed: f64 = p[i].iter().zip(&x0).map(|(a, b)| a * b).sum();
                assert!(
                    (closed - limit[i]).abs() < 1e-10,
                    "{s:?} {closed} {}",
                    limit[i]
                );
            }
        }
    }

    #[test]
    fn a_periodic_class_is_said_to_cycle() {
        let w = vec![vec![0.0, 1.0], vec![1.0, 0.0]];
        assert!(matches!(
            fixed_point(&w, &[1.0, 1.0]),
            Err(Unsettled::Periodic { period: 2, .. })
        ));
        // An anchor breaks the cycle: the anchored voter holds its ballot and
        // the one listening to it takes it.
        let p = fixed_point(&w, &[0.5, 1.0]).unwrap();
        for row in &p {
            assert!(
                (row[0] - 1.0).abs() < 1e-12 && row[1].abs() < 1e-12,
                "{p:?}"
            );
        }
    }

    /// The class search as it was before it kept to full listeners: a
    /// transitive closure over every voter, then the closed groups whose
    /// voters all listen fully.
    fn full_closure_classes(a: &[Vec<f64>], s: &[f64]) -> Vec<Vec<usize>> {
        let n = a.len();
        let mut reach = vec![vec![false; n]; n];
        for i in 0..n {
            reach[i][i] = true;
            for j in 0..n {
                if a[i][j] > 0.0 {
                    reach[i][j] = true;
                }
            }
        }
        for k in 0..n {
            for i in 0..n {
                if reach[i][k] {
                    for j in 0..n {
                        if reach[k][j] {
                            reach[i][j] = true;
                        }
                    }
                }
            }
        }
        let mut seen = vec![false; n];
        let mut out = Vec::new();
        for i in 0..n {
            if seen[i] {
                continue;
            }
            let class: Vec<usize> = (0..n).filter(|&j| reach[i][j] && reach[j][i]).collect();
            for &j in &class {
                seen[j] = true;
            }
            let closed = class
                .iter()
                .all(|&u| (0..n).all(|v| a[u][v] == 0.0 || class.contains(&v)));
            let listening = class.iter().all(|&u| s[u] >= 1.0);
            if closed && listening {
                out.push(class);
            }
        }
        out
    }

    /// Four voters are the fewest that hold a DeGroot class beside two full
    /// listeners joined only through a voter that keeps part of its ballot,
    /// the case keeping the search to full listeners turns on.
    const EVERY_PANEL_UP_TO: usize = 4;

    /// Any susceptibility below one keeps part of the ballot; the search
    /// reads no more of it than that.
    const KEEPS_PART: f64 = 0.5;

    #[test]
    fn the_search_among_full_listeners_finds_the_full_closures_classes() {
        // Every panel up to four voters, not a sample: each set of edges off
        // the diagonal and each set of voters that listen fully, among them
        // all, none and some. The diagonal changes neither what a voter
        // reaches nor whether a group is closed.
        for n in 0..=EVERY_PANEL_UP_TO {
            let pairs: Vec<(usize, usize)> = (0..n)
                .flat_map(|i| (0..n).filter(move |&j| j != i).map(move |j| (i, j)))
                .collect();
            for edges in 0u32..1 << pairs.len() {
                for full in 0u32..1 << n {
                    let s: Vec<f64> = (0..n)
                        .map(|i| {
                            if (full >> i) & 1 == 1 {
                                1.0
                            } else {
                                KEEPS_PART
                            }
                        })
                        .collect();
                    let mut a = vec![vec![0.0; n]; n];
                    for (k, &(i, j)) in pairs.iter().enumerate() {
                        if (edges >> k) & 1 == 1 {
                            a[i][j] = s[i];
                        }
                    }
                    assert_eq!(
                        closed_listening_classes(&a, &s),
                        full_closure_classes(&a, &s),
                        "{n} voters, edges {edges:b} over {pairs:?}, full listeners {full:b}"
                    );
                }
            }
        }
    }

    #[test]
    fn social_power_sums_to_one_and_counts_a_dictator_once() {
        let w = vec![
            vec![1.0, 0.0, 0.0],
            vec![1.0, 0.0, 0.0],
            vec![1.0, 0.0, 0.0],
        ];
        let p = fixed_point(&w, &[1.0, 1.0, 1.0]).unwrap();
        let c = social_power(&p);
        assert!((c.iter().sum::<f64>() - 1.0).abs() < 1e-12);
        assert!((c[0] - 1.0).abs() < 1e-12, "{c:?}");
        assert!((effective_voters(&c) - 1.0).abs() < 1e-12);
        let even = vec![vec![1.0 / 3.0; 3]; 3];
        let c = social_power(&fixed_point(&even, &[1.0, 1.0, 1.0]).unwrap());
        assert!((effective_voters(&c) - 3.0).abs() < 1e-9, "{c:?}");
    }

    #[test]
    fn non_finite_or_negative_weights_are_rejected() {
        let w_nan = vec![vec![0.5, f64::NAN], vec![0.5, 0.5]];
        assert!(matches!(
            fixed_point(&w_nan, &[0.5, 0.5]),
            Err(Unsettled::Singular(_))
        ));
        let w_inf = vec![vec![0.5, f64::INFINITY], vec![0.5, 0.5]];
        assert!(matches!(
            fixed_point(&w_inf, &[0.5, 0.5]),
            Err(Unsettled::Singular(_))
        ));
        let w_neg = vec![vec![0.5, -0.1], vec![0.5, 0.5]];
        assert!(matches!(
            fixed_point(&w_neg, &[0.5, 0.5]),
            Err(Unsettled::Singular(_))
        ));
        let w_ok = vec![vec![0.5, 0.5], vec![0.5, 0.5]];
        assert!(matches!(
            fixed_point(&w_ok, &[f64::NAN, 0.5]),
            Err(Unsettled::Singular(_))
        ));
        assert!(matches!(
            fixed_point(&w_ok, &[0.5, 1.5]),
            Err(Unsettled::Singular(_))
        ));
        assert!(matches!(
            fixed_point(&w_ok, &[0.5]),
            Err(Unsettled::Singular(_))
        ));
    }

    #[test]
    fn one_voter_an_empty_panel_and_a_zero_matrix_stay_finite() {
        let p = fixed_point(&[vec![1.0]], &[1.0]).unwrap();
        assert!((p[0][0] - 1.0).abs() < 1e-12);
        let p = fixed_point(&[vec![0.0]], &[0.0]).unwrap();
        assert!((p[0][0] - 1.0).abs() < 1e-12);
        assert!(fixed_point(&[], &[]).unwrap().is_empty());
        assert!(social_power(&[]).is_empty());
        assert_eq!(effective_voters(&[f64::NAN]), 0.0);
        let w = vec![vec![0.0, 0.0], vec![0.0, 0.0]];
        let p = fixed_point(&w, &[0.0, 0.0]).unwrap();
        for row in &p {
            assert!(row.iter().all(|x| x.is_finite()));
            assert!((row.iter().sum::<f64>() - 1.0).abs() < 1e-12, "{row:?}");
        }
        let tiny = f64::from_bits(1);
        let w = vec![vec![1.0 - tiny, tiny], vec![0.5, 0.5]];
        let p = fixed_point(&w, &[0.5, 0.5]).unwrap();
        assert!(p.iter().all(|row| row.iter().all(|x| x.is_finite())));
    }
}
