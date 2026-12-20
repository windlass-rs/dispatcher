//! [`RemoteAction`]: an action as a caller in another process sees it, its
//! id and the shapes of its input and output, for typed calls over the
//! protocol ([`Client::call`](crate::Client::call), [`mesh::Link`](crate::mesh::Link)).
//!
//! Every [`Action`] whose input serializes and whose output deserializes is
//! one, so an app that links another app's action crate calls it with
//! compile-time types. An app can also publish a small contract crate of
//! `RemoteAction`s (marker types plus the serde types they carry), so its
//! callers needn't link its handlers and their dependencies.

use serde::Serialize;
use serde::de::DeserializeOwned;
use windlass_core::action::Action;

/// An action callable over the protocol with typed input and output.
pub trait RemoteAction {
    /// The action id, e.g. `item.add`.
    const ID: &'static str;
    /// What the call sends.
    type Input: Serialize;
    /// What it returns.
    type Output: DeserializeOwned;
}

impl<A> RemoteAction for A
where
    A: Action,
    A::Input: Serialize,
    A::Output: DeserializeOwned,
{
    const ID: &'static str = <A as Action>::ID;
    type Input = <A as Action>::Input;
    type Output = <A as Action>::Output;
}
