//! 组合在调用方取下一项时生成。不会因为有很多合法回答就截断列表。

/// 对无序候选枚举严格递增下标，有序候选则按顺序枚举无放回抽取。
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Picks {
    n: usize,
    max: usize,
    ordered: bool,
    next: Option<Vec<usize>>,
}

impl Picks {
    pub fn new(n: usize, min: usize, max: usize, ordered: bool) -> Self {
        let max = max.min(n);
        Self {
            n,
            max,
            ordered,
            next: (min <= max).then(|| (0..min).collect()),
        }
    }

    fn advance(&mut self) {
        let Some(v) = self.next.as_mut() else { return };
        let k = v.len();
        for i in (0..k).rev() {
            if self.ordered {
                if let Some(j) = (v[i] + 1..self.n).find(|j| !v[..i].contains(j)) {
                    v[i] = j;
                    let mut value = 0;
                    for t in i + 1..k {
                        while v[..=i].contains(&value) {
                            value += 1;
                        }
                        v[t] = value;
                        value += 1;
                    }
                    return;
                }
            } else if v[i] < self.n - k + i {
                v[i] += 1;
                for j in i + 1..k {
                    v[j] = v[j - 1] + 1;
                }
                return;
            }
        }
        self.next = (k < self.max).then(|| (0..=k).collect());
    }
}

impl Iterator for Picks {
    type Item = Vec<usize>;
    fn next(&mut self) -> Option<Self::Item> {
        let result = self.next.clone()?;
        self.advance();
        Some(result)
    }
}

/// 从各处取计数物。剩余容量之和决定当前项的最小可取值。
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Allocation {
    caps: Vec<u16>,
    suffix: Vec<u64>,
    next: Option<Vec<u16>>,
}

impl Allocation {
    pub fn new(caps: Vec<u16>, count: u16) -> Self {
        let mut suffix = vec![0u64; caps.len() + 1];
        for i in (0..caps.len()).rev() {
            suffix[i] = suffix[i + 1] + caps[i] as u64;
        }
        let mut a = Self {
            caps,
            suffix,
            next: None,
        };
        if count as u64 <= a.suffix[0] {
            let mut first = vec![0; a.caps.len()];
            a.fill(&mut first, 0, count);
            a.next = Some(first);
        }
        a
    }

    fn fill(&self, v: &mut [u16], start: usize, mut need: u16) {
        for (i, value) in v.iter_mut().enumerate().skip(start) {
            *value = (need as u64).saturating_sub(self.suffix[i + 1]) as u16;
            need -= *value;
        }
        debug_assert_eq!(need, 0);
    }
}

impl Iterator for Allocation {
    type Item = Vec<u16>;
    fn next(&mut self) -> Option<Self::Item> {
        let v = self.next.take()?;
        let mut tail = 0;
        for i in (0..v.len()).rev() {
            if tail > 0 && v[i] < self.caps[i] {
                let mut next = v.clone();
                next[i] += 1;
                self.fill(&mut next, i + 1, tail - 1);
                self.next = Some(next);
                break;
            }
            tail += v[i];
        }
        Some(v)
    }
}

/// 选和前缀的保守上下界。终点仍由完整的双值谓词判定。
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Bounds {
    lo: i64,
    hi: i64,
    cheapest: i64,
}
impl Bounds {
    fn add(self, p: i32, at_least: bool) -> Self {
        let (a, b) = ((p & 0xffff) as i64, (p >> 16) as i64);
        let least = if b > 0 || (at_least && b < 0) {
            a.min(b)
        } else {
            a
        };
        Self {
            lo: self.lo + least,
            hi: self.hi + a.max(b),
            cheapest: self.cheapest.min(least),
        }
    }
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Prefix {
    bounds: Bounds,
    next: usize,
    visited: bool,
}
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct SumPicks {
    min: usize,
    max: usize,
    at_least: bool,
    target: i64,
    params: Vec<i32>,
    suffix: Vec<i64>,
    monotone: bool,
    selected: Vec<usize>,
    stack: Vec<Prefix>,
}
impl SumPicks {
    pub(crate) fn new(
        fixed: &[i32],
        params: Vec<i32>,
        target: i32,
        min: usize,
        max: usize,
        at_least: bool,
    ) -> Self {
        let mut suffix = vec![0; params.len() + 1];
        for i in (0..params.len()).rev() {
            suffix[i] = suffix[i + 1] + ((params[i] & 0xffff).max(params[i] >> 16) as i64);
        }
        let start = Bounds {
            lo: 0,
            hi: 0,
            cheapest: i64::MAX,
        };
        let bounds = fixed.iter().fold(start, |a, &p| a.add(p, at_least));
        let monotone = !at_least || fixed.iter().chain(&params).all(|&p| p >= 0);
        Self {
            min,
            max: max.min(params.len()),
            at_least,
            target: target as i64,
            params,
            suffix,
            monotone,
            selected: vec![],
            stack: vec![Prefix {
                bounds,
                next: 0,
                visited: false,
            }],
        }
    }
}
impl Iterator for SumPicks {
    type Item = Vec<usize>;
    fn next(&mut self) -> Option<Self::Item> {
        let mut fuel = usize::MAX;
        self.limited(&mut fuel)
    }
}
impl SumPicks {
    pub(crate) fn finished(&self) -> bool {
        self.stack.is_empty()
    }
    pub(crate) fn limited(&mut self, fuel: &mut usize) -> Option<Vec<usize>> {
        while let Some(p) = self.stack.last_mut() {
            if *fuel == 0 {
                return None;
            }
            *fuel -= 1;
            let size = self.selected.len();
            let b = p.bounds;
            let too_large = self.monotone
                && if self.at_least {
                    b.lo - b.cheapest >= self.target
                } else {
                    b.lo > self.target
                };
            if !p.visited {
                p.visited = true;
                if !too_large && size >= self.min && b.hi >= self.target {
                    return Some(self.selected.clone());
                }
            }
            if too_large
                || size == self.max
                || p.next == self.params.len()
                || size + self.params.len() - p.next < self.min
                || b.hi + self.suffix[p.next] < self.target
            {
                self.stack.pop();
                self.selected.pop();
                continue;
            }
            let i = p.next;
            p.next += 1;
            self.selected.push(i);
            self.stack.push(Prefix {
                bounds: b.add(self.params[i], self.at_least),
                next: i + 1,
                visited: false,
            });
        }
        None
    }
}

/// 精确和按内核的先后顺序处理强制项和可选项。只保留仍可完成的不同剩余目标。
pub(crate) fn sum_ok(params: &[i32], target: i32, at_least: bool) -> bool {
    if at_least {
        let (mut low, mut high, mut cheapest) = (0i64, 0i64, i64::MAX);
        for &p in params {
            let (a, b) = ((p & 0xffff) as i64, (p >> 16) as i64);
            let min = if b == 0 { a } else { a.min(b) };
            low += min;
            high += a.max(b);
            cheapest = cheapest.min(min);
        }
        return high >= target as i64 && low - cheapest < target as i64;
    }
    if target <= 0 || params.is_empty() {
        return false;
    }
    let mut pending = vec![target];
    for (index, &p) in params.iter().enumerate() {
        let (a, b) = (p & 0xffff, p >> 16);
        if index + 1 == params.len() {
            return pending.iter().any(|&r| r == a || r == b);
        }
        let mut next = Vec::with_capacity(pending.len());
        for r in pending {
            if r > a {
                next.push(r - a);
            }
            if b > 0 && b != a && r > b {
                next.push(r - b);
            }
        }
        if next.is_empty() {
            return false;
        }
        next.sort_unstable();
        next.dedup();
        pending = next;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn all_subsets_against_masks() {
        for n in 0..=14 {
            let mut expected = vec![BTreeSet::new(); n + 1];
            for mask in 0..(1 << n) {
                let v = (0..n).filter(|i| mask & (1 << i) != 0).collect::<Vec<_>>();
                expected[v.len()].insert(v);
            }
            for (k, set) in expected.iter().enumerate() {
                let got = Picks::new(n, k, k, false).collect::<Vec<_>>();
                assert_eq!(got.len(), set.len());
                assert_eq!(got.into_iter().collect::<BTreeSet<_>>(), *set);
            }
        }
        assert_eq!(Picks::new(8, 4, 4, false).count(), 70);
        assert_eq!(Picks::new(7, 7, 7, true).count(), 5040);
        let p = Picks::new(4, 0, 4, true).collect::<BTreeSet<_>>();
        assert_eq!(p.len(), 1 + 4 + 12 + 24 + 24);
        assert!(p.contains(&vec![2, 0, 1]));
        assert_eq!(Picks::new(1, 2, 2, false).count(), 0);
    }

    #[test]
    fn charges_against_product() {
        for a in 0..=6 {
            for b in 0..=6 {
                for c in 0..=6 {
                    let mut product = vec![Vec::new(); 20];
                    for i in 0..=a {
                        for j in 0..=b {
                            for k in 0..=c {
                                product[(i + j + k) as usize].push(vec![i, j, k]);
                            }
                        }
                    }
                    for (sum, want) in product.into_iter().enumerate() {
                        assert_eq!(
                            Allocation::new(vec![a, b, c], sum as u16).collect::<Vec<_>>(),
                            want
                        );
                    }
                }
            }
        }
    }
}
