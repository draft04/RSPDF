use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Preference {
    #[default]
    System,
    Spanish,
    English,
}

impl Preference {
    pub const FIRST: usize = 436;
    pub const LAST: usize = 438;
    pub const OPTIONS: [Self; 3] = [Self::System, Self::Spanish, Self::English];

    pub fn command(self) -> usize {
        Self::FIRST + self as usize
    }

    pub fn from_command(command: usize) -> Option<Self> {
        Self::OPTIONS
            .get(command.checked_sub(Self::FIRST)?)
            .copied()
    }

    pub fn english(self) -> bool {
        match self {
            Self::Spanish => false,
            Self::English => true,
            Self::System => {
                // SAFETY: this Win32 query takes no pointers and returns a LANGID.
                let primary_language = unsafe { GetUserDefaultUILanguage() } & 0x03ff;
                primary_language != 0x0a // LANG_SPANISH
            }
        }
    }

    fn encoded(self) -> &'static [u8] {
        match self {
            Self::System => b"rspdf-language-v1=system\n",
            Self::Spanish => b"rspdf-language-v1=es\n",
            Self::English => b"rspdf-language-v1=en\n",
        }
    }

    pub fn read(path: &Path) -> Self {
        let mut bytes = Vec::new();
        if File::open(path)
            .and_then(|file| file.take(64).read_to_end(&mut bytes))
            .is_err()
        {
            return Self::System;
        }
        Self::OPTIONS
            .into_iter()
            .find(|choice| choice.encoded() == bytes)
            .unwrap_or_default()
    }

    pub fn write(self, path: &Path) -> io::Result<()> {
        crate::theme::write_preference(path, self.encoded())
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}
