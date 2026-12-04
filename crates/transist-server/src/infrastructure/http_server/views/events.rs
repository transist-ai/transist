// SPDX-License-Identifier: MPL-2.0
//! Browser-only event filters and bidirectional cursor navigation.

use transist::{EventListQuery, SortOrder};

use super::{
    EventRow,
    helpers::{short_json, url_encode},
};
use crate::application::{ApiProblem, InspectionApiService};

#[derive(Default)]
pub(super) struct EventsView {
    pub rows: Vec<EventRow>,
    pub ascending: bool,
    pub limit: usize,
    pub before: String,
    pub after: String,
    pub range: String,
    pub newer_url: Option<String>,
    pub older_url: Option<String>,
    pub first_url: String,
}

#[derive(Clone, Copy)]
enum Direction {
    Older,
    Newer,
}

impl Direction {
    fn query(self, filters: &EventListQuery, boundary: u64) -> EventListQuery {
        let mut query = filters.clone();
        match self {
            Self::Older => {
                query.before = Some(query.before.map_or(boundary, |before| before.min(boundary)));
                query.order = SortOrder::Desc;
            }
            Self::Newer => {
                query.after = Some(query.after.map_or(boundary, |after| after.max(boundary)));
                query.order = SortOrder::Asc;
            }
        }
        query
    }
}

/// Loads the events nearest the cursor, retaining the requested display order
/// and the original exclusive bounds in both navigation directions.
pub(super) fn load(
    inspection: &InspectionApiService,
    run_id: &str,
    filters: EventListQuery,
    older: Option<u64>,
    newer: Option<u64>,
) -> Result<EventsView, ApiProblem> {
    let query = match (older, newer) {
        (Some(_), Some(_)) => return Err(ApiProblem::invalid_request("use only one event cursor")),
        (Some(id), None) => Direction::Older.query(&filters, id),
        (None, Some(id)) => Direction::Newer.query(&filters, id),
        (None, None) => filters.clone(),
    };
    let page = inspection.list_events(run_id, &query)?;
    let ascending = matches!(filters.order, SortOrder::Asc);
    let mut url = format!(
        "/inspect/runs/{}?tab=events&order={}&limit={}",
        url_encode(run_id),
        if ascending { "asc" } else { "desc" },
        page.pagination.limit
    );
    for (name, value) in [("before", filters.before), ("after", filters.after)] {
        if let Some(value) = value {
            url.push_str(&format!("&{name}={value}"));
        }
    }
    let mut view = EventsView {
        ascending,
        limit: page.pagination.limit,
        before: filters.before.map(|id| id.to_string()).unwrap_or_default(),
        after: filters.after.map(|id| id.to_string()).unwrap_or_default(),
        first_url: format!("{url}#run-tabs"),
        ..EventsView::default()
    };
    let query_ascending = matches!(query.order, SortOrder::Asc);
    if let Some((first, last)) = page.data.first().zip(page.data.last()) {
        let (low, high) = if query_ascending {
            (first, last)
        } else {
            (last, first)
        };
        view.range = format!("Events #{}–#{}", low.event_id, high.event_id);
        let has_more = page.pagination.total > page.data.len();
        let other_side_exists =
            |direction: Direction, boundary: &str| -> Result<bool, ApiProblem> {
                let Ok(boundary) = boundary.parse() else {
                    return Ok(false);
                };
                let mut probe = direction.query(&filters, boundary);
                probe.limit = 1;
                Ok(!inspection.list_events(run_id, &probe)?.data.is_empty())
            };
        // The query total covers its own direction. Only cursor pages need to
        // check the other direction, which can disappear as the log changes.
        if if query_ascending {
            has_more
        } else {
            (older.is_some() || newer.is_some())
                && other_side_exists(Direction::Newer, &high.event_id)?
        } {
            view.newer_url = Some(format!(
                "{url}&newer={}#run-tabs",
                url_encode(&high.event_id)
            ));
        }
        if if !query_ascending {
            has_more
        } else {
            (older.is_some() || newer.is_some())
                && other_side_exists(Direction::Older, &low.event_id)?
        } {
            view.older_url = Some(format!(
                "{url}&older={}#run-tabs",
                url_encode(&low.event_id)
            ));
        }
    }
    view.rows = page
        .data
        .into_iter()
        .map(|event| EventRow {
            event_id: event.event_id,
            timestamp: event.timestamp,
            event_type: event.event_type,
            step_id: event.step_id,
            summary_short: short_json(&event.summary, 200),
        })
        .collect();
    if ascending != query_ascending {
        view.rows.reverse();
    }
    Ok(view)
}
