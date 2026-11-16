use anyhow::Result;

use crate::model::MediaSnapshot;

pub(crate) mod artist;
pub(crate) mod smtc;

pub(crate) use smtc::*;

pub(crate) trait MediaSource {
    fn current(&mut self) -> Result<MediaSnapshot>;
}
