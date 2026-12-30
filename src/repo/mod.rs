//! SQL queries, one file per aggregate. The only module that contains SQL.

/// The cover of `posts` as a JSON object `{path, width, height, alt,
/// variants}` (`variants` as stored, an array or null), NULL without one.
macro_rules! cover_json {
    () => {
        "(SELECT json_object('path', m.path, 'width', m.width, 'height', m.height, \
         'alt', m.alt, 'variants', json(m.variants)) \
         FROM media m WHERE m.id = posts.cover_media_id)"
    };
}

pub mod about;
pub mod account_links;
pub mod audit;
mod backup_objects;
mod backup_snapshot;
pub mod backups;
pub mod cleanup;
mod cleanup_tools;
pub mod html_posts;
pub mod media;
mod media_library;
mod media_processing;
pub mod notifications;
pub mod portfolio;
mod post_lists;
mod post_search;
pub mod posts;
pub mod revisions;
pub mod sessions;
pub mod settings;
pub mod site_images;
pub mod site_reset;
pub mod tags;
pub mod themes;
pub mod user_identities;
pub mod users;
pub mod views;
