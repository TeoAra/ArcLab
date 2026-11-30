//! The tables a loader reads: imports, delay-loaded imports, exports, thread-local
//! storage and base relocations.

use crate::{Image, ImageError, dir};

/// The most modules and functions a table may list before it is taken as damaged.
const MOST_MODULES: usize = 4096;
const MOST_FUNCTIONS: usize = 1 << 20;

/// One function a module is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Import {
    /// By name, with the loader's hint into the module's name table.
    Name { hint: u16, name: String },
    /// By ordinal.
    Ordinal(u16),
}

impl Import {
    /// The name, or `#<ordinal>`.
    pub fn label(&self) -> String {
        match self {
            Import::Name { name, .. } => name.clone(),
            Import::Ordinal(n) => format!("#{n}"),
        }
    }
}

/// A module the image imports from, and what it asks of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportModule {
    pub name: String,
    pub functions: Vec<Import>,
    /// Where the loader writes the functions' addresses.
    pub address_table_rva: u32,
}

/// One exported function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Export {
    pub ordinal: u32,
    pub name: Option<String>,
    /// Its RVA; 0 for a forwarder.
    pub rva: u32,
    /// `module.function` when the export forwards to another module.
    pub forward: Option<String>,
}

/// The export table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exports {
    pub name: String,
    pub ordinal_base: u32,
    pub entries: Vec<Export>,
}

/// The thread-local storage directory (`IMAGE_TLS_DIRECTORY64`), as virtual addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tls {
    pub raw_data_start: u64,
    pub raw_data_end: u64,
    pub index_address: u64,
    pub callbacks: Vec<u64>,
    pub zero_fill: u32,
    pub characteristics: u32,
}

/// What the base relocation table holds, by kind (`IMAGE_REL_BASED_*`, the entry's top
/// four bits; kind 0 is padding).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Relocations {
    pub blocks: u32,
    pub entries: u32,
    pub by_kind: [u32; 16],
}

impl Image<'_> {
    /// The modules the image imports from (the import directory), in table order.
    pub fn imports(&self) -> Result<Vec<ImportModule>, ImageError> {
        let Some(d) = self.directory(dir::IMPORT) else {
            return Ok(Vec::new());
        };
        let mut modules = Vec::new();
        for i in 0.. {
            if i == MOST_MODULES {
                return Err(ImageError::TooLong {
                    what: "the import table",
                });
            }
            let at = d.rva.wrapping_add(20 * i as u32);
            let what = "an import descriptor";
            let names = self.u32_rva(at, what)?;
            let name = self.u32_rva(at.wrapping_add(12), what)?;
            let addresses = self.u32_rva(at.wrapping_add(16), what)?;
            if names == 0 && name == 0 && addresses == 0 {
                break;
            }
            // Images without a name table keep the names in the address table until bound.
            let thunks = if names != 0 { names } else { addresses };
            modules.push(ImportModule {
                name: self.str_at(name, "an imported module's name")?,
                functions: self.thunks(thunks, false)?,
                address_table_rva: addresses,
            });
        }
        Ok(modules)
    }

    /// The modules the image loads on first use (the delay import directory).
    pub fn delay_imports(&self) -> Result<Vec<ImportModule>, ImageError> {
        let Some(d) = self.directory(dir::DELAY_IMPORT) else {
            return Ok(Vec::new());
        };
        let mut modules = Vec::new();
        for i in 0.. {
            if i == MOST_MODULES {
                return Err(ImageError::TooLong {
                    what: "the delay import table",
                });
            }
            let at = d.rva.wrapping_add(32 * i as u32);
            let what = "a delay import descriptor";
            let attributes = self.u32_rva(at, what)?;
            let name = self.u32_rva(at.wrapping_add(4), what)?;
            let addresses = self.u32_rva(at.wrapping_add(12), what)?;
            let names = self.u32_rva(at.wrapping_add(16), what)?;
            if name == 0 {
                break;
            }
            // Attribute bit 0: the fields are RVAs; old images give virtual addresses.
            let rva = |v: u32| -> Result<u32, ImageError> {
                if attributes & 1 != 0 {
                    return Ok(v);
                }
                self.va_to_rva(u64::from(v))
                    .ok_or(ImageError::UnmappedRva { what, rva: v })
            };
            modules.push(ImportModule {
                name: self.str_at(rva(name)?, "a delay-loaded module's name")?,
                functions: self.thunks(rva(names)?, attributes & 1 == 0)?,
                address_table_rva: rva(addresses)?,
            });
        }
        Ok(modules)
    }

    /// A name table: 64-bit thunks up to a zero one. `va_names`: the name entries are
    /// virtual addresses, not RVAs (old delay import tables).
    fn thunks(&self, rva: u32, va_names: bool) -> Result<Vec<Import>, ImageError> {
        let mut out = Vec::new();
        for j in 0.. {
            if j == MOST_FUNCTIONS {
                return Err(ImageError::TooLong {
                    what: "an import name table",
                });
            }
            let thunk = self.u64_rva(rva.wrapping_add(8 * j as u32), "an import thunk")?;
            if thunk == 0 {
                break;
            }
            if thunk & (1 << 63) != 0 {
                out.push(Import::Ordinal(thunk as u16));
                continue;
            }
            let entry = if va_names {
                self.va_to_rva(thunk).ok_or(ImageError::UnmappedRva {
                    what: "an import name",
                    rva: thunk as u32,
                })?
            } else {
                (thunk & 0x7fff_ffff) as u32
            };
            out.push(Import::Name {
                hint: self.u16_rva(entry, "an import hint")?,
                name: self.str_at(entry.wrapping_add(2), "an import name")?,
            });
        }
        Ok(out)
    }

    /// The export table, if the image has one.
    pub fn exports(&self) -> Result<Option<Exports>, ImageError> {
        let Some(d) = self.directory(dir::EXPORT) else {
            return Ok(None);
        };
        let what = "the export directory";
        let name = self.u32_rva(d.rva.wrapping_add(12), what)?;
        let ordinal_base = self.u32_rva(d.rva.wrapping_add(16), what)?;
        let functions = self.u32_rva(d.rva.wrapping_add(20), what)? as usize;
        let names = self.u32_rva(d.rva.wrapping_add(24), what)? as usize;
        let function_table = self.u32_rva(d.rva.wrapping_add(28), what)?;
        let name_table = self.u32_rva(d.rva.wrapping_add(32), what)?;
        let ordinal_table = self.u32_rva(d.rva.wrapping_add(36), what)?;
        if functions > MOST_FUNCTIONS || names > MOST_FUNCTIONS {
            return Err(ImageError::TooLong {
                what: "the export table",
            });
        }
        let inside =
            |rva: u32| (u64::from(d.rva)..u64::from(d.rva) + u64::from(d.size)).contains(&u64::from(rva));
        let mut entries = Vec::with_capacity(functions);
        for i in 0..functions {
            let rva = self.u32_rva(function_table.wrapping_add(4 * i as u32), "an exported function")?;
            // An RVA inside the export directory is a forwarder string.
            let forward = if inside(rva) {
                Some(self.str_at(rva, "an export forwarder")?)
            } else {
                None
            };
            entries.push(Export {
                ordinal: ordinal_base.wrapping_add(i as u32),
                name: None,
                rva: if forward.is_some() { 0 } else { rva },
                forward,
            });
        }
        for i in 0..names {
            let index =
                usize::from(self.u16_rva(ordinal_table.wrapping_add(2 * i as u32), "an export ordinal")?);
            let at = self.u32_rva(name_table.wrapping_add(4 * i as u32), "an export name")?;
            if let Some(entry) = entries.get_mut(index) {
                entry.name = Some(self.str_at(at, "an export name")?);
            }
        }
        Ok(Some(Exports {
            name: self.str_at(name, "the export table's module name")?,
            ordinal_base,
            entries,
        }))
    }

    /// The thread-local storage directory, if the image has one.
    pub fn tls(&self) -> Result<Option<Tls>, ImageError> {
        let Some(d) = self.directory(dir::TLS) else {
            return Ok(None);
        };
        let what = "the TLS directory";
        let callbacks_at = self.u64_rva(d.rva.wrapping_add(24), what)?;
        let mut callbacks = Vec::new();
        if callbacks_at != 0 {
            let start = self.va_to_rva(callbacks_at).ok_or(ImageError::UnmappedRva {
                what: "the TLS callbacks",
                rva: callbacks_at as u32,
            })?;
            for k in 0.. {
                if k == 1024 {
                    return Err(ImageError::TooLong {
                        what: "the TLS callbacks",
                    });
                }
                let callback = self.u64_rva(start.wrapping_add(8 * k), "a TLS callback")?;
                if callback == 0 {
                    break;
                }
                callbacks.push(callback);
            }
        }
        Ok(Some(Tls {
            raw_data_start: self.u64_rva(d.rva, what)?,
            raw_data_end: self.u64_rva(d.rva.wrapping_add(8), what)?,
            index_address: self.u64_rva(d.rva.wrapping_add(16), what)?,
            callbacks,
            zero_fill: self.u32_rva(d.rva.wrapping_add(32), what)?,
            characteristics: self.u32_rva(d.rva.wrapping_add(36), what)?,
        }))
    }

    /// What the base relocation table holds (empty if the image has none).
    pub fn relocations(&self) -> Result<Relocations, ImageError> {
        let mut out = Relocations::default();
        let Some(d) = self.directory(dir::BASE_RELOCATION) else {
            return Ok(out);
        };
        let mut at = 0u32;
        while at < d.size {
            let block = d.rva.wrapping_add(at);
            let size = self.u32_rva(block.wrapping_add(4), "a relocation block")?;
            if size < 8 || size > d.size - at {
                return Err(ImageError::TooLong {
                    what: "a relocation block",
                });
            }
            let entries = (size - 8) / 2;
            let words = self.bytes_at(
                block.wrapping_add(8),
                entries as usize * 2,
                "a relocation block's entries",
            )?;
            for pair in words.as_chunks::<2>().0 {
                let entry = u16::from_le_bytes(*pair);
                out.by_kind[usize::from(entry >> 12)] += 1;
            }
            out.blocks += 1;
            out.entries += entries;
            at += size;
        }
        Ok(out)
    }
}
