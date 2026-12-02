#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellKind {
    U8 = 1,
    U16 = 2,
    U32 = 3,
    U64 = 4,
    I16 = 5,
    I32 = 6,
    Text32 = 7,
    Text256 = 8,
    F32 = 9,
}

impl CellKind {
    pub const fn bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 | Self::I16 => 2,
            Self::U32 | Self::I32 | Self::F32 => 4,
            Self::U64 => 8,
            Self::Text32 => 32,
            Self::Text256 => 256,
        }
    }
}

/// Fixed-size NUL-padded UTF-8 text cell.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Text<const N: usize>(pub [u8; N]);

impl<const N: usize> Text<N> {
    pub fn as_str(&self) -> &str {
        let end = self.0.iter().position(|byte| *byte == 0).unwrap_or(N);
        std::str::from_utf8(&self.0[..end]).unwrap_or("")
    }
}

pub type Text32 = Text<32>;
pub type Text256 = Text<256>;

impl<const N: usize> Default for Text<N> {
    fn default() -> Self {
        Self([0; N])
    }
}

pub trait Cell: Copy {
    const UNKNOWN: Self;
    const KIND: CellKind;
}

macro_rules! cell {
    ($($ty:ty => $unknown:expr, $kind:ident;)*) => {
        $(
            impl Cell for $ty {
                const UNKNOWN: Self = $unknown;
                const KIND: CellKind = CellKind::$kind;
            }

            const _: () = assert!(std::mem::size_of::<$ty>() == CellKind::$kind.bytes());
        )*
    };
}

cell! {
    u8 => u8::MAX, U8;
    u16 => u16::MAX, U16;
    u32 => u32::MAX, U32;
    u64 => u64::MAX, U64;
    i16 => i16::MIN, I16;
    i32 => i32::MIN, I32;
    f32 => f32::NAN, F32;
    Text32 => Text([0; 32]), Text32;
    Text256 => Text([0; 256]), Text256;
}

pub const fn flag(value: bool) -> u8 {
    value as u8
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColumnInfo {
    pub name: &'static str,
    pub kind: CellKind,
    pub doc: &'static str,
}

/// A table as a type: its documentation and columns, known without a value, and the storage a reader fills and a
/// publisher copies. Only `table!` implements it.
pub trait Table {
    const DOC: &'static str;
    const COLUMNS: &'static [ColumnInfo];
    fn rows(&self) -> usize;
    fn column_ptr(&self, index: usize) -> *const u8;
    fn clear(&mut self);
    fn set_rows(&mut self, rows: usize);
    /// Empties every column and makes room for `rows` cells; the cells are written through `column_mut_ptr`, then `set_len`.
    fn reserve_rows(&mut self, rows: usize);
    /// # Safety
    /// Every column holds `rows` initialized cells in its reserved room.
    unsafe fn set_len(&mut self, rows: usize);
    fn column_mut_ptr(&mut self, index: usize) -> *mut u8;
}

/// The read side of any table as an object, for code that walks every table and names none: the row count and each
/// column's first cell. A `Table` is one.
pub trait Columns {
    fn rows(&self) -> usize;
    fn column_ptr(&self, index: usize) -> *const u8;
}

impl<T: Table> Columns for T {
    fn rows(&self) -> usize {
        Table::rows(self)
    }

    fn column_ptr(&self, index: usize) -> *const u8 {
        Table::column_ptr(self, index)
    }
}

/// The write side of any table as an object, which stays inside the crate: a publication fills a table by index. Every
/// cell type is plain bytes, so a column is filled by copying `rows * kind.bytes()` bytes. A `Table` is one.
pub(crate) trait ColumnsMut {
    fn set_rows(&mut self, rows: usize);
    fn reserve_rows(&mut self, rows: usize);
    /// # Safety
    /// Every column holds `rows` initialized cells in its reserved room.
    unsafe fn set_len(&mut self, rows: usize);
    fn column_mut_ptr(&mut self, index: usize) -> *mut u8;
}

impl<T: Table> ColumnsMut for T {
    fn set_rows(&mut self, rows: usize) {
        Table::set_rows(self, rows)
    }

    fn reserve_rows(&mut self, rows: usize) {
        Table::reserve_rows(self, rows)
    }

    unsafe fn set_len(&mut self, rows: usize) {
        unsafe { Table::set_len(self, rows) }
    }

    fn column_mut_ptr(&mut self, index: usize) -> *mut u8 {
        Table::column_mut_ptr(self, index)
    }
}

/// Declares a table and its row type; the `///` comments of table and columns become `DOC` and `ColumnInfo::doc`.
macro_rules! table {
    ($(#[doc = $doc:literal])* $name:ident, $row:ident { $($(#[doc = $cdoc:literal])* $col:ident: $ty:ty,)+ }) => {
        $(#[doc = $doc])*
        #[derive(Clone, Debug, Default, PartialEq)]
        pub struct $name {
            $($(#[doc = $cdoc])* pub $col: Vec<$ty>,)+
        }

        /// One row of
        #[doc = concat!("[`", stringify!($name), "`].")]
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct $row {
            $($(#[doc = $cdoc])* pub $col: $ty,)+
        }

        impl $row {
            pub const UNKNOWN: Self = Self { $($col: <$ty as $crate::columns::Cell>::UNKNOWN,)+ };
        }

        impl $name {
            pub fn push(&mut self, row: $row) {
                $(self.$col.push(row.$col);)+
            }

            pub fn extend(&mut self, rows: &[$row]) {
                $(self.$col.extend(rows.iter().map(|row| row.$col));)+
            }

            pub fn row(&self, index: usize) -> Option<$row> {
                Some($row { $($col: *self.$col.get(index)?,)+ })
            }
        }

        impl $crate::columns::Table for $name {
            const DOC: &'static str = concat!($($doc, "\n",)*);
            const COLUMNS: &'static [$crate::columns::ColumnInfo] = &[
                $($crate::columns::ColumnInfo {
                    name: stringify!($col),
                    kind: <$ty as $crate::columns::Cell>::KIND,
                    doc: concat!($($cdoc, "\n",)*),
                },)+
            ];

            fn rows(&self) -> usize {
                [$(self.$col.len(),)+][0]
            }

            fn column_ptr(&self, index: usize) -> *const u8 {
                [$(self.$col.as_ptr().cast::<u8>(),)+]
                    .get(index)
                    .copied()
                    .unwrap_or_else(|| panic!("column {index} out of range"))
            }

            fn clear(&mut self) {
                $(self.$col.clear();)+
            }

            fn set_rows(&mut self, rows: usize) {
                $(self.$col.resize(rows, <$ty as $crate::columns::Cell>::UNKNOWN);)+
            }

            fn reserve_rows(&mut self, rows: usize) {
                $(
                    self.$col.clear();
                    self.$col.reserve(rows);
                )+
            }

            unsafe fn set_len(&mut self, rows: usize) {
                $(unsafe { self.$col.set_len(rows) };)+
            }

            fn column_mut_ptr(&mut self, index: usize) -> *mut u8 {
                [$(self.$col.as_mut_ptr().cast::<u8>(),)+]
                    .get(index)
                    .copied()
                    .unwrap_or_else(|| panic!("column {index} out of range"))
            }
        }
    };
}

pub(crate) use table;
