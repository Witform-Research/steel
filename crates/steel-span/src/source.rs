use std::fmt;

/// Stable index of a source file in a [`SourceMap`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FileId(pub u32);

/// A half-open byte range within one source file.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Span {
    pub file: FileId,
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub const fn new(file: FileId, start: u32, end: u32) -> Self {
        Self { file, start, end }
    }

    pub const fn empty(file: FileId, at: u32) -> Self {
        Self::new(file, at, at)
    }

    pub const fn len(self) -> u32 {
        self.end.saturating_sub(self.start)
    }

    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.start, self.end)
    }
}

/// An owned source file. Spans use UTF-8 byte offsets into `source`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceFile {
    id: FileId,
    name: String,
    source: String,
}

impl SourceFile {
    pub fn id(&self) -> FileId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn source(&self) -> &str {
        &self.source
    }
}

/// Owns the source text used during a compilation and resolves spans for diagnostics.
#[derive(Clone, Debug, Default)]
pub struct SourceMap {
    files: Vec<SourceFile>,
}

impl SourceMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_file(&mut self, name: impl Into<String>, source: impl Into<String>) -> FileId {
        let id = FileId(u32::try_from(self.files.len()).unwrap_or(u32::MAX));
        self.files.push(SourceFile {
            id,
            name: name.into(),
            source: source.into(),
        });
        id
    }

    pub fn file(&self, id: FileId) -> Option<&SourceFile> {
        self.files.get(id.0 as usize)
    }

    pub fn source(&self, id: FileId) -> Option<&str> {
        self.file(id).map(SourceFile::source)
    }

    pub fn name(&self, id: FileId) -> Option<&str> {
        self.file(id).map(SourceFile::name)
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_files_receive_stable_ids() {
        let mut map = SourceMap::new();
        let first = map.add_file("one.stl", "fn main() {}");
        let second = map.add_file("two.stl", "");
        assert_eq!(first, FileId(0));
        assert_eq!(second, FileId(1));
        assert_eq!(map.name(first), Some("one.stl"));
        assert_eq!(map.source(second), Some(""));
    }

    #[test]
    fn spans_are_half_open_byte_ranges() {
        let span = Span::new(FileId(3), 4, 9);
        assert_eq!(span.len(), 5);
        assert!(!span.is_empty());
        assert!(Span::empty(FileId(3), 9).is_empty());
    }
}
