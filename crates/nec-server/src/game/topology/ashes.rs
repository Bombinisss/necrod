//! ISClearAshes targets one object, even when several piles share a tile.
use super::{timed_action, Argument, At, Game, Reject, TimedRequest};

pub(in crate::game) type Job = super::gather::Tile;

impl Game {
    pub(in crate::game) fn prepare_ash_removal(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid clear ashes")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, _)) if *id == actor)
        {
            return Err("wrong actor clearing ashes");
        }
        let Some(Argument::Object(obj)) = Argument::named(&args, "ashes") else {
            return Err("missing ash pile");
        };
        self.ash_job(actor, (obj.x, obj.y, obj.z.into()), obj.index)
    }

    pub(in crate::game) fn ash_job(
        &mut self,
        actor: i16,
        at: At,
        index: i16,
    ) -> Result<Job, &'static str> {
        let tile = self.loose_tile(actor, at, index)?;
        let tiles = self.map.as_ref().ok_or("map unavailable")?.tiles();
        if !["floors_burnt_01_1", "floors_burnt_01_2"]
            .iter()
            .any(|name| tiles.sprite_id(name) == Some(tile.sprite))
        {
            return Err("object is not ashes");
        }
        Ok(tile)
    }

    pub(in crate::game) fn finish_ash_removal(
        &mut self,
        actor: i16,
        job: Job,
    ) -> Result<(), Reject> {
        let (at, index) = (job.at, job.index);
        if self
            .ash_job(actor, at, index)
            .map_err(Reject::Unsupported)?
            != job
        {
            return Err(Reject::Unsupported("ash pile changed"));
        }
        self.consume_tile(job, None, &[])
    }
}
