# Changelog

## 0.6.0

First release maintained by Joeypc6 after arismoko.

### Added

- **Region title API**: other mods can give sets of chunks a title, an optional subtitle and a colour with `travelerstitles::api::replace(source, regions)` and remove them with `api::clear(source)`. The title shows on entering the region and repeats only after 10 seconds outside. With no region registered nothing changes.
- **Titles from other mods** setting under Options → Mods to turn region titles off.
- `TitleKind::Region` on the `travelerstitles:title_display` event.

### Changed

- Built for Sunrise Dev 814d486.
