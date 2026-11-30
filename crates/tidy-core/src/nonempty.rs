//! A `Vec` that is never empty.

/// A vector with at least one element. The constructor is the only way in.
#[derive(Clone, Debug, PartialEq)]
pub struct NonEmptyVec<T>(Vec<T>);

impl<T> NonEmptyVec<T> {
    /// `None` when `v` is empty.
    pub fn new(v: Vec<T>) -> Option<Self> {
        (!v.is_empty()).then_some(Self(v))
    }

    pub fn as_slice(&self) -> &[T] {
        &self.0
    }

    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.0.iter()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Always `false`. Kept so the type reads like a slice.
    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, T> {
        self.0.iter_mut()
    }

    pub fn first(&self) -> &T {
        &self.0[0]
    }

    pub fn into_vec(self) -> Vec<T> {
        self.0
    }

    /// Remove element `i`. `None` when `i` is out of range or the element is the only one left:
    /// the vector never becomes empty.
    pub fn remove(&mut self, i: usize) -> Option<T> {
        (self.0.len() > 1 && i < self.0.len()).then(|| self.0.remove(i))
    }

    /// Insert at `i`. `Err(value)` when `i > len`.
    pub fn insert(&mut self, i: usize, value: T) -> Result<(), T> {
        if i > self.0.len() {
            return Err(value);
        }
        self.0.insert(i, value);
        Ok(())
    }
}

impl<'a, T> IntoIterator for &'a mut NonEmptyVec<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter_mut()
    }
}

impl<'a, T> IntoIterator for &'a NonEmptyVec<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_is_refused() {
        assert!(NonEmptyVec::<u8>::new(vec![]).is_none());
        assert_eq!(NonEmptyVec::new(vec![1, 2]).unwrap().len(), 2);
    }

    #[test]
    fn last_element_cannot_be_removed() {
        let mut v = NonEmptyVec::new(vec![1, 2]).unwrap();
        assert_eq!(v.remove(5), None);
        assert_eq!(v.remove(0), Some(1));
        assert_eq!(v.remove(0), None);
        assert_eq!(v.as_slice(), &[2]);
    }

    #[test]
    fn insert_checks_range() {
        let mut v = NonEmptyVec::new(vec![1]).unwrap();
        assert_eq!(v.insert(2, 9), Err(9));
        assert_eq!(v.insert(1, 9), Ok(()));
        assert_eq!(v.insert(0, 8), Ok(()));
        assert_eq!(v.as_slice(), &[8, 1, 9]);
    }
}
