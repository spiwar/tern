//! Files and directories only their owner may use, opening a path without
//! following a link in its place, and symbolic links on every system.
//!
//! [`private_dirs`] and [`private_files`] create directories and files with
//! mode 0700 and 0600 on Unix; on Windows they inherit their parent's ACL,
//! which a profile directory's keeps other users out of. [`open_no_follow`]
//! refuses a symlink (on Windows any reparse point) where the file should
//! be, and on Unix does not wait on a FIFO. [`symlink`] and [`copy_link`]
//! make links as Windows needs them, file or directory links, and on
//! Windows `junction` a folder link any user may make; the browser has no
//! file system to link in. On Windows [`changed`] says when a file
//! last changed, renames included, [`owned_by_me`] whether a file is the
//! user's to trust, and [`written_only_by_me`] whether its DACL also keeps
//! others from writing it. [`links`] counts a file's names. [`sync`] makes a
//! written file durable, on network shares too.

use std::{
	fs::{DirBuilder, File, OpenOptions},
	io,
	path::Path,
};

/// A builder of directories only their owner may enter: mode 0700 on Unix,
/// the parent's inherited ACL elsewhere.
pub fn private_dirs() -> DirBuilder {
	#[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix sets a mode"))]
	let mut builder = DirBuilder::new();
	#[cfg(unix)]
	std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
	builder
}

/// Open options whose new files only their owner may read and write: mode
/// 0600 on Unix, the directory's inherited ACL elsewhere. A file that
/// exists keeps its permissions.
pub fn private_files() -> OpenOptions {
	#[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix sets a mode"))]
	let mut options = OpenOptions::new();
	#[cfg(unix)]
	std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
	options
}

/// Syncs `file`'s data and metadata to disk, as far as its file system can.
///
/// Use it instead of [`File::sync_all`] for files where the user keeps
/// theirs. On Apple systems `sync_all` is `fcntl(F_FULLFSYNC)`, which also
/// empties the drive's cache and which some file systems (SMB shares) refuse;
/// those get a plain `fsync(2)`.
///
/// # Errors
/// When the file cannot be synced, such as on an I/O error or a full disk.
pub fn sync(file: &File) -> io::Result<()> {
	#[cfg(target_vendor = "apple")]
	{
		or_if_unsupported(file.sync_all(), || fsync(file))
	}
	#[cfg(not(target_vendor = "apple"))]
	{
		file.sync_all()
	}
}

/// `full`, or what `plain` gives when `full` failed as unsupported. Any other
/// failure stays: a later `fsync` may succeed although data was lost.
#[cfg(any(target_vendor = "apple", test))]
fn or_if_unsupported(
	full: io::Result<()>,
	plain: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
	match full {
		Err(error) if error.kind() == io::ErrorKind::Unsupported => plain(),
		full => full,
	}
}

/// `fsync(2)`, retried when a signal interrupts it.
#[cfg(target_vendor = "apple")]
fn fsync(file: &File) -> io::Result<()> {
	use std::os::fd::AsRawFd as _;
	loop {
		// SAFETY: `file` keeps its descriptor open for the call.
		if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
			return Ok(());
		}
		let error = io::Error::last_os_error();
		if error.kind() != io::ErrorKind::Interrupted {
			return Err(error);
		}
	}
}

/// The time a Windows `FILETIME` of `ticks` (100 ns since 1601) names;
/// `None` when [`std::time::SystemTime`] cannot hold it.
#[cfg(windows)]
pub(crate) fn file_time(ticks: u64) -> Option<std::time::SystemTime> {
	use std::time::{Duration, UNIX_EPOCH};

	/// From 1601, where file times count from, to 1970.
	const TO_UNIX: Duration = Duration::from_hours(3_234_576);
	UNIX_EPOCH
		.checked_sub(TO_UNIX)?
		.checked_add(Duration::from_nanos(ticks.saturating_mul(100)))
}

/// When the file at `path` last changed, its data or its metadata (NTFS's
/// change time).
///
/// Renaming a file into place moves it, while its creation time may stay
/// the replaced file's (file system tunneling hands it to a name reused
/// within seconds) and its modification time the archive's it came from.
/// `None` when the file cannot be opened or the file system keeps none
/// (FAT).
#[cfg(windows)]
pub fn changed(path: &Path) -> Option<std::time::SystemTime> {
	use std::os::windows::io::AsRawHandle as _;

	use windows_sys::Win32::Storage::FileSystem::{
		FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx,
	};
	let file = File::open(path).ok()?;
	let size = u32::try_from(size_of::<FILE_BASIC_INFO>()).ok()?;
	// SAFETY: plain data, valid all zeroes.
	let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
	// SAFETY: an open file's handle; `info` is writable for `size` bytes,
	// what `FileBasicInfo` fills.
	let ok = unsafe {
		GetFileInformationByHandleEx(
			file.as_raw_handle(),
			FileBasicInfo,
			(&raw mut info).cast(),
			size,
		)
	};
	let ticks = u64::try_from(info.ChangeTime)
		.ok()
		.filter(|&ticks| ok != 0 && ticks != 0)?;
	file_time(ticks)
}

/// How many names (hard links) `file` has; 0 on Unix once all are removed.
///
/// # Errors
/// When its metadata cannot be read.
#[cfg(any(unix, windows))]
pub fn links(file: &File) -> io::Result<u64> {
	#[cfg(unix)]
	{
		Ok(std::os::unix::fs::MetadataExt::nlink(&file.metadata()?))
	}
	#[cfg(windows)]
	{
		use std::os::windows::io::AsRawHandle as _;

		use windows_sys::Win32::Storage::FileSystem::{
			BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
		};
		// SAFETY: plain data, valid all zeroes.
		let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
		// SAFETY: an open file's handle; `info` is writable and outlives the
		// call.
		if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) } == 0 {
			return Err(io::Error::last_os_error());
		}
		Ok(info.nNumberOfLinks.into())
	}
}

/// A file's owner and DACL.
#[cfg(windows)]
struct Security {
	/// What holds both, from `GetSecurityInfo`.
	descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR,
	/// The owner, in `descriptor`.
	owner:      windows_sys::Win32::Security::PSID,
	/// The DACL, in `descriptor`; null when the file has none, which lets
	/// everyone do everything.
	dacl:       *mut windows_sys::Win32::Security::ACL,
}

#[cfg(windows)]
impl Security {
	/// `file`'s, which must be open for reading.
	fn of(file: &File) -> io::Result<Self> {
		use std::{os::windows::io::AsRawHandle as _, ptr};

		use windows_sys::Win32::Security::{
			Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
			DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
		};
		let mut security = Self {
			descriptor: ptr::null_mut(),
			owner:      ptr::null_mut(),
			dacl:       ptr::null_mut(),
		};
		// SAFETY: a live file handle with read access and out-parameters; the
		// descriptor holds the owner and the DACL and is freed on drop.
		let error = unsafe {
			GetSecurityInfo(
				file.as_raw_handle(),
				SE_FILE_OBJECT,
				OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
				&raw mut security.owner,
				ptr::null_mut(),
				&raw mut security.dacl,
				ptr::null_mut(),
				&raw mut security.descriptor,
			)
		};
		if error == 0 {
			Ok(security)
		} else {
			Err(io::Error::from_raw_os_error(error.cast_signed()))
		}
	}

	/// Whether the owner is `me`, the administrators or the system.
	fn trusted_owner(&self, me: &crate::sid::User) -> bool {
		trusted(me, self.owner)
	}

	/// Whether the DACL lets nobody but `me`, the administrators, the system
	/// and the file's owner write the file, or change who may. Denials are
	/// not weighed: they only narrow what this finds.
	fn written_only_by(&self, me: &crate::sid::User) -> io::Result<bool> {
		use windows_sys::Win32::{
			Foundation::{GENERIC_ALL, GENERIC_WRITE},
			Security::{
				ACCESS_ALLOWED_ACE, GetAce, INHERIT_ONLY_ACE, IsWellKnownSid, PSID,
				WinCreatorOwnerRightsSid,
			},
			Storage::FileSystem::{FILE_APPEND_DATA, FILE_WRITE_DATA, WRITE_DAC, WRITE_OWNER},
		};

		/// The rights that change the file's data or its security.
		const WRITE: u32 =
			FILE_WRITE_DATA | FILE_APPEND_DATA | WRITE_DAC | WRITE_OWNER | GENERIC_WRITE | GENERIC_ALL;
		/// `ACCESS_ALLOWED_ACE_TYPE`, `ACCESS_ALLOWED_CALLBACK_ACE_TYPE`: a
		/// mask, then a SID.
		const ALLOWED: [u8; 2] = [0x0, 0x9];
		/// The compound, object and callback object types that allow, whose SID
		/// is elsewhere; files have none, so one is taken as someone else's.
		const ALLOWED_OTHERWISE: [u8; 3] = [0x4, 0x5, 0xb];

		if self.dacl.is_null() {
			return Ok(false);
		}
		// SAFETY: a DACL in the live descriptor.
		let count = unsafe { (*self.dacl).AceCount };
		for index in 0..u32::from(count) {
			let mut ace = std::ptr::null_mut();
			// SAFETY: the live DACL, an index below its count, an
			// out-parameter.
			if unsafe { GetAce(self.dacl, index, &raw mut ace) } == 0 {
				return Err(io::Error::last_os_error());
			}
			let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
			// SAFETY: every entry starts with this header.
			let header = unsafe { (*ace).Header };
			let plain = ALLOWED.contains(&header.AceType);
			if u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0
				|| !(plain || ALLOWED_OTHERWISE.contains(&header.AceType))
			{
				continue;
			}
			// SAFETY: in every type that allows, the mask follows the header.
			if unsafe { (*ace).Mask } & WRITE == 0 {
				continue;
			}
			// SAFETY: the address of a field in the live entry, read only for
			// the types that have a SID there.
			let sid: PSID = unsafe { &raw mut (*ace).SidStart }.cast();
			// SAFETY: a valid SID, checked to be one by its entry's type.
			let owner_rights = || unsafe { IsWellKnownSid(sid, WinCreatorOwnerRightsSid) != 0 };
			if !plain || !(trusted(me, sid) || owner_rights()) {
				return Ok(false);
			}
		}
		Ok(true)
	}
}

#[cfg(windows)]
impl Drop for Security {
	fn drop(&mut self) {
		// SAFETY: allocated by GetSecurityInfo (or null), freed once.
		unsafe { windows_sys::Win32::Foundation::LocalFree(self.descriptor) };
	}
}

/// Whether the valid `sid` is `me`, the administrators or the system, who
/// could write anything of the user's anyway.
#[cfg(windows)]
fn trusted(me: &crate::sid::User, sid: windows_sys::Win32::Security::PSID) -> bool {
	use windows_sys::Win32::Security::{
		IsWellKnownSid, WinBuiltinAdministratorsSid, WinLocalSystemSid,
	};
	me.is(sid)
		// SAFETY: a valid SID.
		|| unsafe {
			IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
				|| IsWellKnownSid(sid, WinLocalSystemSid) != 0
		}
}

/// Whether `file` (opened for reading, a directory too) belongs to this
/// user, the administrators or the system.
///
/// The administrators and the system could write anything of the user's
/// anyway; a file another user made is not the user's to trust. Its DACL is
/// not examined ([`written_only_by_me`] does): files under the user's
/// profile inherit one that admits the user, the administrators and the
/// system only.
///
/// Unix callers compare the owner's uid instead; Windows has no uid.
///
/// # Errors
/// When its owner or this process's user cannot be read.
#[cfg(windows)]
pub fn owned_by_me(file: &File) -> io::Result<bool> {
	Ok(Security::of(file)?.trusted_owner(&crate::sid::User::current()?))
}

/// Whether `file` (opened for reading) is [`owned_by_me`] and its DACL lets
/// nobody but this user, the administrators and the system write it or
/// change its owner or DACL, wherever it is. Others may read it.
///
/// Unix callers use `strict::foreign_writers` instead.
///
/// # Errors
/// When its owner, its DACL or this process's user cannot be read.
#[cfg(windows)]
pub fn written_only_by_me(file: &File) -> io::Result<bool> {
	let me = crate::sid::User::current()?;
	let security = Security::of(file)?;
	Ok(security.trusted_owner(&me) && security.written_only_by(&me)?)
}

/// Opens `path` with `options` without following a link in its place.
///
/// On Unix with `O_NOFOLLOW | O_NONBLOCK` (opening a FIFO does not wait for
/// a writer; the flag stays set), on Windows the reparse point itself, which
/// is then refused. Replaces custom flags `options` had.
///
/// # Errors
/// When `path` is a symlink (on Windows any reparse point: junctions and
/// mount points too), or cannot be opened with `options`.
pub fn open_no_follow(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
	#[cfg(unix)]
	{
		std::os::unix::fs::OpenOptionsExt::custom_flags(options, libc::O_NOFOLLOW | libc::O_NONBLOCK);
		options.open(path)
	}
	#[cfg(windows)]
	{
		use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};

		use windows_sys::Win32::Storage::FileSystem::{
			FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
		};
		let file = options
			.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
			.open(path)?;
		if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
			return Err(io::Error::new(
				io::ErrorKind::InvalidInput,
				stencil_i18n::tr!("fs.link_not_followed").into_owned(),
			));
		}
		Ok(file)
	}
	#[cfg(not(any(unix, windows)))]
	{
		options.open(path)
	}
}

/// What a symbolic link points at, which Windows links differently (a file
/// link to a directory does not open); Unix makes one kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkTo {
	/// A file, or anything on Unix.
	File,
	/// A directory.
	Dir,
}

/// Makes `link` a symbolic link to `target`, which is what `to` says.
///
/// # Errors
/// When `link` exists or cannot be made: on Windows also without the
/// privilege or Developer Mode symlinks need, in the browser always.
pub fn symlink(target: impl AsRef<Path>, link: impl AsRef<Path>, to: LinkTo) -> io::Result<()> {
	#[cfg(unix)]
	{
		let _ = to;
		std::os::unix::fs::symlink(target, link)
	}
	#[cfg(windows)]
	{
		match to {
			LinkTo::File => std::os::windows::fs::symlink_file(target, link),
			LinkTo::Dir => std::os::windows::fs::symlink_dir(target, link),
		}
	}
	#[cfg(not(any(unix, windows)))]
	{
		let _ = (target, link, to);
		Err(io::ErrorKind::Unsupported.into())
	}
}

/// Makes `link`, which must not exist, a directory junction to `target`, an
/// absolute folder path.
///
/// A junction is a link to a folder Windows makes for any user,
/// without the privilege or Developer Mode [`symlink`] needs. `fs::read_link`
/// reads it and `fs::remove_dir` removes it, never what it points at.
///
/// # Errors
/// When `target` is relative or too long for a junction, or `link` cannot be
/// made (a failed junction leaves no folder behind).
#[cfg(windows)]
pub fn junction(target: &Path, link: &Path) -> io::Result<()> {
	use std::os::windows::{ffi::OsStrExt as _, fs::OpenOptionsExt as _, io::AsRawHandle as _};

	use windows_sys::Win32::{
		Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT},
		System::IO::DeviceIoControl,
	};

	/// A mount point's (junction's) reparse tag.
	const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xa000_0003;
	/// `FSCTL_SET_REPARSE_POINT`.
	const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00a4;

	if !target.is_absolute() {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			stencil_i18n::tr!("fs.junction_absolute").into_owned(),
		));
	}
	// The print name is the plain path; the substitute name the NT one.
	let text = target.as_os_str().encode_wide().collect::<Vec<u16>>();
	let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
	let print = text.strip_prefix(verbatim.as_slice()).unwrap_or(&text);
	let substitute: Vec<u16> = r"\??\"
		.encode_utf16()
		.chain(print.iter().copied())
		.collect();
	let too_long = || {
		io::Error::new(
			io::ErrorKind::InvalidInput,
			stencil_i18n::tr!("fs.junction_long").into_owned(),
		)
	};
	let substitute_len = u16::try_from(substitute.len() * 2).map_err(|_| too_long())?;
	let print_len = u16::try_from(print.len() * 2).map_err(|_| too_long())?;
	// Offsets and lengths (4 × u16), then both names, each NUL-terminated.
	let data_len =
		u16::try_from(8 + (substitute.len() + 1 + print.len() + 1) * 2).map_err(|_| too_long())?;
	let mut buffer = Vec::with_capacity(8 + usize::from(data_len));
	buffer.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
	buffer.extend_from_slice(&data_len.to_le_bytes());
	buffer.extend_from_slice(&0u16.to_le_bytes());
	buffer.extend_from_slice(&0u16.to_le_bytes());
	buffer.extend_from_slice(&substitute_len.to_le_bytes());
	buffer.extend_from_slice(&(substitute_len + 2).to_le_bytes());
	buffer.extend_from_slice(&print_len.to_le_bytes());
	for unit in substitute.iter().chain(&[0]).chain(print).chain(&[0]) {
		buffer.extend_from_slice(&unit.to_le_bytes());
	}
	let len = u32::try_from(buffer.len()).map_err(|_| too_long())?;

	std::fs::create_dir(link)?;
	let made = OpenOptions::new()
		.write(true)
		.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
		.open(link)
		.and_then(|folder| {
			let mut returned = 0u32;
			// SAFETY: `folder` is an open handle for the call's length; the
			// input buffer is `len` initialized bytes; there is no output
			// buffer and no overlapped I/O.
			let ok = unsafe {
				DeviceIoControl(
					folder.as_raw_handle(),
					FSCTL_SET_REPARSE_POINT,
					buffer.as_ptr().cast(),
					len,
					std::ptr::null_mut(),
					0,
					&raw mut returned,
					std::ptr::null_mut(),
				)
			};
			if ok == 0 {
				Err(io::Error::last_os_error())
			} else {
				Ok(())
			}
		});
	if made.is_err() {
		let _ = std::fs::remove_dir(link);
	}
	made
}

/// Makes `to` a symbolic link like `from`: the same target, and on Windows
/// the same kind of link (file or directory).
///
/// # Errors
/// When `from` is not a symlink, or `to` cannot be made ([`symlink`]).
pub fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
	let target = std::fs::read_link(from)?;
	#[cfg(windows)]
	let kind = {
		use std::os::windows::fs::FileTypeExt as _;
		if std::fs::symlink_metadata(from)?
			.file_type()
			.is_symlink_dir()
		{
			LinkTo::Dir
		} else {
			LinkTo::File
		}
	};
	#[cfg(not(windows))]
	let kind = LinkTo::File;
	symlink(target, to, kind)
}

#[cfg(test)]
mod sync_tests {
	use std::io::{self, ErrorKind};

	use super::or_if_unsupported;

	#[test]
	fn only_an_unsupported_full_sync_falls_back() {
		let kind = |result: io::Result<()>| result.map_err(|error| error.kind());
		let unsupported = || Err(ErrorKind::Unsupported.into());

		assert_eq!(kind(or_if_unsupported(unsupported(), || Ok(()))), Ok(()));
		assert_eq!(
			kind(or_if_unsupported(unsupported(), || Err(ErrorKind::StorageFull.into()))),
			Err(ErrorKind::StorageFull),
			"the plain sync's own failure is reported"
		);
		assert_eq!(
			kind(or_if_unsupported(Err(ErrorKind::StorageFull.into()), || Ok(()))),
			Err(ErrorKind::StorageFull),
			"a real failure is not hidden by a second sync"
		);
	}

	/// The errno smbfs refuses `F_FULLFSYNC` with.
	#[cfg(unix)]
	#[test]
	fn enotsup_counts_as_unsupported() {
		let refused = Err(io::Error::from_raw_os_error(libc::ENOTSUP));
		assert!(or_if_unsupported(refused, || Ok(())).is_ok());
	}
}

#[cfg(all(test, windows))]
mod tests {
	use std::{
		fs::{File, OpenOptions},
		os::windows::ffi::OsStrExt as _,
		path::Path,
		ptr,
	};

	use windows_sys::Win32::Security::{
		Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
		DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, SetFileSecurityW,
	};

	use super::{LinkTo, Security, owned_by_me, symlink, written_only_by_me};
	use crate::sid::User;

	/// `text`, NUL-terminated.
	fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
		text.encode_wide().chain([0]).collect()
	}

	/// The DACL `sddl` spells, without an owner.
	fn parse(sddl: &str) -> Security {
		let mut security = Security {
			descriptor: ptr::null_mut(),
			owner:      ptr::null_mut(),
			dacl:       ptr::null_mut(),
		};
		let (mut present, mut defaulted) = (0, 0);
		// SAFETY: a NUL-terminated string and out-parameters; the DACL is in
		// the descriptor, which `security` frees.
		let parsed = unsafe {
			ConvertStringSecurityDescriptorToSecurityDescriptorW(
				wide(sddl.as_ref()).as_ptr(),
				SDDL_REVISION_1,
				&raw mut security.descriptor,
				ptr::null_mut(),
			) != 0
				&& GetSecurityDescriptorDacl(
					security.descriptor,
					&raw mut present,
					&raw mut security.dacl,
					&raw mut defaulted,
				) != 0
		};
		assert!(parsed, "{sddl}: {}", std::io::Error::last_os_error());
		security
	}

	/// A DACL giving everything to me, the administrators and the system, and
	/// what `more` says.
	fn mine_and(more: &str) -> String {
		let me = User::current().unwrap().sid_string().unwrap();
		format!("D:P(A;;FA;;;{me})(A;;FA;;;BA)(A;;FA;;;SY){more}")
	}

	#[test]
	fn a_dacl_that_lets_others_write_or_take_over_is_not_mine_alone() {
		let me = User::current().unwrap();
		for (more, expected) in [
			("", true),
			("(A;;FR;;;WD)", true),
			// Nobody gains by a denial, an entry for what a folder would hold,
			// or the owner's rights.
			("(D;;FW;;;WD)", true),
			("(A;OICIIO;FA;;;WD)", true),
			("(A;;FA;;;S-1-3-4)", true),
			("(A;;FW;;;WD)", false),
			("(A;;FA;;;BU)", false),
			("(A;;GA;;;AU)", false),
			("(A;;WD;;;WD)", false),
			("(A;;WO;;;WD)", false),
		] {
			assert_eq!(parse(&mine_and(more)).written_only_by(&me).unwrap(), expected, "{more}");
		}
		let mut none = parse(&mine_and(""));
		none.dacl = ptr::null_mut();
		assert!(!none.written_only_by(&me).unwrap(), "no DACL admits everyone");
	}

	#[test]
	fn a_file_of_mine_is_written_only_by_me_until_its_dacl_lets_others() {
		let path = std::env::temp_dir().join(format!("stencil-os-dacl-{}", std::process::id()));
		File::create(&path).unwrap();
		for (more, expected) in [("", true), ("(A;;FR;;;WD)", true), ("(A;;FW;;;WD)", false)] {
			let dacl = mine_and(more);
			let security = parse(&dacl);
			// SAFETY: a NUL-terminated path and a live descriptor.
			let set = unsafe {
				SetFileSecurityW(
					wide(path.as_os_str()).as_ptr(),
					DACL_SECURITY_INFORMATION,
					security.descriptor,
				)
			};
			assert!(set != 0, "{dacl}: {}", std::io::Error::last_os_error());
			// As pairing opens it, and as a login does.
			for file in [OpenOptions::new().read(true).append(true).open(&path), File::open(&path)] {
				let file = file.unwrap();
				assert!(owned_by_me(&file).unwrap(), "{dacl}");
				assert_eq!(written_only_by_me(&file).unwrap(), expected, "{dacl}");
			}
		}
		std::fs::remove_file(&path).unwrap();
	}

	/// Without the privilege or Developer Mode Windows refuses with
	/// `ERROR_PRIVILEGE_NOT_HELD`; with Developer Mode the link must be made.
	#[test]
	fn symlink_made_in_temp_dir() {
		let dir = std::env::temp_dir().join(format!("stencil-os-symlink-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let target = dir.join("target.txt");
		std::fs::write(&target, "linked").unwrap();
		let link = dir.join("link.txt");
		let _ = std::fs::remove_file(&link);
		match symlink(&target, &link, LinkTo::File) {
			Ok(()) => {
				assert_eq!(std::fs::read_link(&link).unwrap(), target);
				assert_eq!(std::fs::read_to_string(&link).unwrap(), "linked");
			},
			Err(error) if error.raw_os_error() == Some(1314) => {},
			Err(error) => panic!("symlink failed: {error}"),
		}
		std::fs::remove_dir_all(&dir).unwrap();
	}
}
