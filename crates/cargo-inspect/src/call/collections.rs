#[derive(Debug, PartialEq, Eq)]
pub(crate) struct OneOrMore<T> {
    first: T,
    more:  Vec<T>,
}

impl<T> OneOrMore<T> {
    pub(crate) fn map(self, mut map: impl FnMut(T) -> T) -> Self {
        Self::new(map(self.first), self.more.into_iter().map(map).collect())
    }

    pub(crate) const fn new(first: T, more: Vec<T>) -> Self { Self { first, more } }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TwoOrMore<T> {
    first:  T,
    second: T,
    more:   Vec<T>,
}

impl<T> TwoOrMore<T> {
    pub(crate) const fn new(first: T, second: T, more: Vec<T>) -> Self {
        Self {
            first,
            second,
            more,
        }
    }

    pub(crate) fn try_map<U, E>(
        self,
        mut map: impl FnMut(T) -> Result<U, E>,
    ) -> Result<TwoOrMore<U>, E> {
        Ok(TwoOrMore::new(
            map(self.first)?,
            map(self.second)?,
            self.more.into_iter().map(map).collect::<Result<_, _>>()?,
        ))
    }
}

#[cfg(test)]
impl<T> OneOrMore<T> {
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        std::iter::once(&self.first).chain(&self.more)
    }
}
#[cfg(test)]
impl<T> TwoOrMore<T> {
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        [&self.first, &self.second].into_iter().chain(&self.more)
    }
}
