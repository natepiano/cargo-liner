pub(crate) enum WorktreeEntryLookup<T> {
    IndexOutOfRange,
    Found(T),
}

impl<T> WorktreeEntryLookup<T> {
    pub(super) fn map<U>(self, project: impl FnOnce(T) -> U) -> WorktreeEntryLookup<U> {
        match self {
            Self::IndexOutOfRange => WorktreeEntryLookup::IndexOutOfRange,
            Self::Found(value) => WorktreeEntryLookup::Found(project(value)),
        }
    }

    pub(crate) fn into_option(self) -> Option<T> {
        match self {
            Self::Found(value) => Some(value),
            Self::IndexOutOfRange => None,
        }
    }
}

pub(crate) enum WorktreeMemberLookup<T> {
    CheckoutOutOfRange,
    CheckoutIsPackage,
    GroupOutOfRange,
    MemberOutOfRange,
    Found(T),
}

impl<T> WorktreeMemberLookup<T> {
    pub(super) fn map<U>(self, project: impl FnOnce(T) -> U) -> WorktreeMemberLookup<U> {
        match self {
            Self::CheckoutOutOfRange => WorktreeMemberLookup::CheckoutOutOfRange,
            Self::CheckoutIsPackage => WorktreeMemberLookup::CheckoutIsPackage,
            Self::GroupOutOfRange => WorktreeMemberLookup::GroupOutOfRange,
            Self::MemberOutOfRange => WorktreeMemberLookup::MemberOutOfRange,
            Self::Found(value) => WorktreeMemberLookup::Found(project(value)),
        }
    }

    pub(crate) fn into_option(self) -> Option<T> {
        match self {
            Self::Found(value) => Some(value),
            Self::CheckoutOutOfRange
            | Self::CheckoutIsPackage
            | Self::GroupOutOfRange
            | Self::MemberOutOfRange => None,
        }
    }
}

pub(crate) enum WorktreeVendoredLookup<T> {
    CheckoutOutOfRange,
    VendoredOutOfRange,
    Found(T),
}

impl<T> WorktreeVendoredLookup<T> {
    pub(super) fn map<U>(self, project: impl FnOnce(T) -> U) -> WorktreeVendoredLookup<U> {
        match self {
            Self::CheckoutOutOfRange => WorktreeVendoredLookup::CheckoutOutOfRange,
            Self::VendoredOutOfRange => WorktreeVendoredLookup::VendoredOutOfRange,
            Self::Found(value) => WorktreeVendoredLookup::Found(project(value)),
        }
    }

    pub(crate) fn into_option(self) -> Option<T> {
        match self {
            Self::Found(value) => Some(value),
            Self::CheckoutOutOfRange | Self::VendoredOutOfRange => None,
        }
    }
}

pub(crate) enum WorktreeMemberVendoredLookup<T> {
    CheckoutOutOfRange,
    CheckoutIsPackage,
    GroupOutOfRange,
    MemberOutOfRange,
    VendoredOutOfRange,
    Found(T),
}

impl<T> WorktreeMemberVendoredLookup<T> {
    pub(crate) fn into_option(self) -> Option<T> {
        match self {
            Self::Found(value) => Some(value),
            Self::CheckoutOutOfRange
            | Self::CheckoutIsPackage
            | Self::GroupOutOfRange
            | Self::MemberOutOfRange
            | Self::VendoredOutOfRange => None,
        }
    }
}
