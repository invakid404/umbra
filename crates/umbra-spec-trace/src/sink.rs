use std::io::{self, Write};
use std::net::{Shutdown, TcpStream};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

pub(crate) enum Sink {
    Unix(UnixStream),
    Tcp(TcpStream),
}

macro_rules! delegate {
    ($self:expr, $method:ident $(, $arg:expr)*) => {
        match $self {
            Sink::Unix(stream) => stream.$method($($arg),*),
            Sink::Tcp(stream) => stream.$method($($arg),*),
        }
    };
}

impl Sink {
    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        delegate!(self, set_write_timeout, timeout)
    }

    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        delegate!(self, shutdown, how)
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        match self {
            Self::Unix(stream) => stream.try_clone().map(Self::Unix),
            Self::Tcp(stream) => stream.try_clone().map(Self::Tcp),
        }
    }
}

impl AsRawFd for Sink {
    fn as_raw_fd(&self) -> RawFd {
        delegate!(self, as_raw_fd)
    }
}

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        delegate!(self, write, bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        delegate!(self, flush)
    }
}
