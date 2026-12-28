//! Growable CPU bitset with the mask operations the grouping and the
//! topology reader rely on.

use std::fmt;
use std::io;

#[cfg(feature = "verify")]
mod proof;

#[cfg_attr(feature = "verify", vstd::prelude::verus_spec)]
const BITS_PER_WORD: usize = u64::BITS as usize;

/// A set of CPU ids backed by a growable bit vector.
///
/// Sets grow on demand; all binary operations
/// accept operands of different lengths.
#[cfg_attr(feature = "verify", vstd::prelude::verus_verify)]
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CpuSet {
    words: Vec<u64>,
}

#[cfg_attr(feature = "verify", vstd::prelude::verus_verify)]
impl CpuSet {
    /// The empty set.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec(set => ensures set.bounded()))]
    pub fn new() -> CpuSet {
        CpuSet { words: Vec::new() }
    }

    /// Add `cpu` to the set.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec(ensures proof::added(*vstd::prelude::old(self), cpu, *final(self)), proof::set_keeps(*vstd::prelude::old(self), cpu, *final(self))))]
    pub fn set(&mut self, cpu: usize) {
        #[cfg(feature = "verify")]
        vstd::prelude::proof!(proof::lemma_words(cpu));
        let word = cpu / BITS_PER_WORD;
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        self.words[word] |= 1u64 << (cpu % BITS_PER_WORD);
    }

    /// Remove `cpu` from the set.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec(ensures proof::removed(*vstd::prelude::old(self), cpu, *final(self)), vstd::prelude::old(self).bounded() ==> final(self).bounded()))]
    pub fn clear(&mut self, cpu: usize) {
        #[cfg(feature = "verify")]
        vstd::prelude::proof!(proof::lemma_words(cpu));
        if let Some(word) = self.words.get_mut(cpu / BITS_PER_WORD) {
            *word &= !(1u64 << (cpu % BITS_PER_WORD));
        }
    }

    /// Whether `cpu` is in the set.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec(yes => ensures yes == proof::has(*self, cpu)))]
    pub fn test(&self, cpu: usize) -> bool {
        #[cfg(feature = "verify")]
        vstd::prelude::proof!(proof::lemma_words(cpu));
        self.words
            .get(cpu / BITS_PER_WORD)
            .is_some_and(
                #[cfg_attr(verus_only, vstd::prelude::verus_spec(yes: bool => ensures yes == proof::bit(*w, cpu)))]
                |w| w & (1u64 << (cpu % BITS_PER_WORD)) != 0,
            )
    }

    /// Number of CPUs in the set. The set must not have grown for one of the
    /// 64 highest CPU numbers: it then has room for more than `usize::MAX`.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec(n => requires self.bounded(), ensures self.counted(n)))]
    pub fn weight(&self) -> usize {
        let mut n = 0;
        #[cfg_attr(verus_only, vstd::prelude::verus_spec(iter => invariant self.weighed(iter.index(), n)))]
        for w in &self.words {
            #[cfg(feature = "verify")]
            vstd::prelude::proof!(proof::lemma_count(w));
            n += w.count_ones() as usize;
        }
        n
    }

    /// Whether the set is empty.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec(none => ensures none == self.none()))]
    pub fn is_empty(&self) -> bool {
        self.words.iter().all(
            #[cfg_attr(verus_only, vstd::prelude::verus_spec(zero: bool => ensures zero == (*w == 0)))]
            |w| *w == 0,
        )
    }

    /// Lowest CPU in the set.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec(cpu => requires self.bounded(), ensures proof::is_cpu_or_none(cpu)))]
    pub fn first(&self) -> Option<usize> {
        self.iter().next()
    }

    /// Highest CPU in the set.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec(cpu => requires self.bounded(), ensures proof::is_cpu_or_none(cpu)))]
    pub fn last(&self) -> Option<usize> {
        #[cfg_attr(verus_only, vstd::prelude::verus_spec(invariant self.bounded()))]
        for (i, &w) in self.words.iter().enumerate().rev() {
            if w != 0 {
                return Some(i * BITS_PER_WORD + (BITS_PER_WORD - 1 - w.leading_zeros() as usize));
            }
        }
        None
    }

    /// Iterate over CPUs in the set in ascending order.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec(cpus => requires self.bounded(), ensures proof::walks(cpus)))]
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.words.len() * BITS_PER_WORD).filter(move |&cpu| self.test(cpu))
    }

    /// Lowest CPU in the set that is `from` or higher.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec(next => ensures proof::at_least(next, from)))]
    fn next_from(&self, from: usize) -> Option<usize> {
        let mut cpu = from;
        #[cfg_attr(verus_only, vstd::prelude::verus_spec(invariant proof::at_least(Some(cpu), from), decreases CpuSet::left(Some(cpu))))]
        while cpu / BITS_PER_WORD < self.words.len() {
            if self.test(cpu) {
                return Some(cpu);
            }
            if cpu == usize::MAX {
                break;
            }
            cpu += 1;
        }
        None
    }

    /// Lowest CPU in the set above `cpu`.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec(next => ensures proof::above(next, cpu)))]
    fn after(&self, cpu: usize) -> Option<usize> {
        if cpu == usize::MAX {
            None
        } else {
            self.next_from(cpu + 1)
        }
    }

    /// `self & other`.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec(both => ensures both.within(*self), both.within(*other)))]
    pub fn and(&self, other: &CpuSet) -> CpuSet {
        CpuSet {
            words: self
                .words
                .iter()
                .zip(&other.words)
                .map(|(a, b)| a & b)
                .collect(),
        }
    }

    /// `self | other`.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec(set => ensures self.bounded() && other.bounded() ==> set.bounded()))]
    pub fn or(&self, other: &CpuSet) -> CpuSet {
        let mut words = vec![0u64; self.words.len().max(other.words.len())];
        #[cfg_attr(verus_only, vstd::prelude::verus_spec)]
        for (i, w) in words.iter_mut().enumerate() {
            *w = self.words.get(i).copied().unwrap_or(0) | other.words.get(i).copied().unwrap_or(0);
        }
        CpuSet { words }
    }

    /// `self & !other`.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec(set => ensures self.bounded() ==> set.bounded()))]
    pub fn andnot(&self, other: &CpuSet) -> CpuSet {
        CpuSet {
            words: self
                .words
                .iter()
                .enumerate()
                .map(|(i, a)| a & !other.words.get(i).copied().unwrap_or(0))
                .collect(),
        }
    }

    /// Whether the sets share any CPU.
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec)]
    pub fn intersects(&self, other: &CpuSet) -> bool {
        self.words.iter().zip(&other.words).any(|(a, b)| a & b != 0)
    }
}

impl CpuSet {
    /// Parse the sysfs cpulist format, e.g. `"0-3,8,10-11"`. An empty
    /// (or whitespace-only) string is the empty set.
    // TRUSTED: parses text, with `str` functions that Verus cannot read. Unit
    // tests check what it returns.
    pub fn from_cpulist(s: &str) -> io::Result<CpuSet> {
        let bad = |part: &str| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid cpulist range {part:?}"),
            )
        };
        let mut set = CpuSet::new();
        for part in s.trim().split(',').filter(|p| !p.is_empty()) {
            let (lo, hi) = match part.split_once('-') {
                Some((lo, hi)) => (lo, hi),
                None => (part, part),
            };
            let lo: usize = lo.parse().map_err(|_| bad(part))?;
            let hi: usize = hi.parse().map_err(|_| bad(part))?;
            if lo > hi {
                return Err(bad(part));
            }
            for cpu in lo..=hi {
                set.set(cpu);
            }
        }
        Ok(set)
    }
}

#[cfg_attr(feature = "verify", vstd::prelude::verus_verify)]
impl FromIterator<usize> for CpuSet {
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec)]
    fn from_iter<T: IntoIterator<Item = usize>>(iter: T) -> CpuSet {
        iter.into_iter().fold(CpuSet::new(), |mut set, cpu| {
            set.set(cpu);
            set
        })
    }
}

/// Formats as a cpulist (`0-3,8`), the inverse of [`CpuSet::from_cpulist`].
#[cfg_attr(feature = "verify", vstd::prelude::verus_verify)]
impl fmt::Display for CpuSet {
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec)]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut sep = "";
        let mut run: Option<(usize, usize)> = None;
        let mut next = self.next_from(0);
        #[cfg_attr(verus_only, vstd::prelude::verus_spec(invariant proof::run_below(run, next), decreases CpuSet::left(next)))]
        while let Some(cpu) = next {
            next = self.after(cpu);
            run = match run {
                Some((lo, hi)) if cpu == hi + 1 => Some((lo, cpu)),
                Some(done) => {
                    write_run(f, sep, done)?;
                    sep = ",";
                    Some((cpu, cpu))
                }
                None => Some((cpu, cpu)),
            };
        }
        if let Some(done) = run {
            write_run(f, sep, done)?;
        }
        Ok(())
    }
}

/// One run of a cpulist: `lo`, or `lo-hi`.
#[cfg_attr(feature = "verify", vstd::prelude::verus_spec)]
fn write_run(f: &mut fmt::Formatter<'_>, sep: &str, (lo, hi): (usize, usize)) -> fmt::Result {
    if lo == hi {
        write!(f, "{sep}{lo}")
    } else {
        write!(f, "{sep}{lo}-{hi}")
    }
}

#[cfg_attr(feature = "verify", vstd::prelude::verus_verify)]
impl fmt::Debug for CpuSet {
    #[cfg_attr(feature = "verify", vstd::prelude::verus_spec)]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CpuSet({self})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_ops() {
        let mut a = CpuSet::new();
        assert!(a.is_empty());
        assert_eq!(a.first(), None);
        a.set(1);
        a.set(64);
        a.set(65);
        assert!(a.test(64) && !a.test(63));
        assert_eq!(a.weight(), 3);
        assert_eq!(a.first(), Some(1));
        assert_eq!(a.last(), Some(65));
        assert_eq!(a.iter().collect::<Vec<_>>(), vec![1, 64, 65]);

        a.clear(64);
        assert_eq!(a.weight(), 2);
        a.clear(1000); // out of range is a no-op
        let b: CpuSet = [0, 1, 65].into_iter().collect();
        assert_eq!(a.and(&b).iter().collect::<Vec<_>>(), vec![1, 65]);
        assert_eq!(a.or(&b).iter().collect::<Vec<_>>(), vec![0, 1, 65]);
        assert_eq!(b.andnot(&a).iter().collect::<Vec<_>>(), vec![0]);
        assert!(a.intersects(&b));
        assert!(!CpuSet::new().intersects(&b));
    }

    #[test]
    fn empty_words_at_the_end() {
        let mut a = CpuSet::new();
        assert_eq!(a.last(), None);
        a.set(3);
        a.set(200);
        a.clear(200);
        assert_eq!(a.last(), Some(3));
        assert_eq!(a.weight(), 1);
        assert_eq!(a.iter().collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn cpulist_across_words() {
        for list in ["62-65,127-128", "63", "64", "0-191"] {
            assert_eq!(CpuSet::from_cpulist(list).unwrap().to_string(), list);
        }
    }

    #[test]
    fn cpulist_round_trip() {
        for s in ["", "0", "0-3", "0-3,8,10-11", "1,3,5"] {
            let set = CpuSet::from_cpulist(s).unwrap();
            assert_eq!(set.to_string(), s, "round-trip of {s:?}");
        }
        assert_eq!(CpuSet::from_cpulist(" 0-2\n").unwrap().weight(), 3);
        assert!(CpuSet::from_cpulist("3-1").is_err());
        assert!(CpuSet::from_cpulist("x").is_err());
    }
}
