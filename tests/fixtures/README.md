# AniList test inputs

Captured on 2026-12-20 from the public [AniList GraphQL API](https://graphql.anilist.co) without authentication.

- [collection-shape.json](collection-shape.json) contains the field names of `MediaListCollection`, `MediaListGroup` and `MediaList`, plus the argument names for `score` and `customLists`. The container check compares its test data with that schema.
- [anonymous-viewer.json](anonymous-viewer.json) contains the status and message from an HTTP 401 response to `query ViewerInfo { Viewer { id name updatedAt } }`.

The valid list entries, malformed responses and outage scenarios are synthetic test cases. No user library contents were captured.

To refresh the shape, run this introspection query and keep the field and argument names.

```graphql
query CollectionShape {
  collection: __type(name: "MediaListCollection") { fields { name } }
  group: __type(name: "MediaListGroup") { fields { name } }
  entry: __type(name: "MediaList") { fields { name args { name } } }
}
```
