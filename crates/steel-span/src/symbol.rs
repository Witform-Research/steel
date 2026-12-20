use std::collections::HashMap;

/// Compact index into an [`Interner`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Symbol(pub u32);

/// Deduplicates identifier strings and gives AST nodes compact stable handles.
#[derive(Clone, Debug, Default)]
pub struct Interner {
    values: Vec<Box<str>>,
    indices: HashMap<Box<str>, Symbol>,
}

impl Interner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn intern(&mut self, text: &str) -> Symbol {
        if let Some(symbol) = self.indices.get(text) {
            return *symbol;
        }

        let symbol = Symbol(u32::try_from(self.values.len()).unwrap_or(u32::MAX));
        let owned: Box<str> = text.into();
        self.indices.insert(owned.clone(), symbol);
        self.values.push(owned);
        symbol
    }

    pub fn resolve(&self, symbol: Symbol) -> Option<&str> {
        self.values.get(symbol.0 as usize).map(Box::as_ref)
    }

    pub fn lookup(&self, text: &str) -> Option<Symbol> {
        self.indices.get(text).copied()
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_text_resolves_to_the_same_symbol() {
        let mut interner = Interner::new();
        let first = interner.intern("main");
        let second = interner.intern("main");
        assert_eq!(first, second);
        assert_eq!(interner.resolve(first), Some("main"));
        assert_eq!(interner.len(), 1);
    }
}
