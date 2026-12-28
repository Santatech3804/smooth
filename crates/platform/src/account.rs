//! The picture of whoever is signed in.
use crate::image::{self, Pixels};
use crate::util::reg_text;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// The sizes Windows keeps it in.
const SIZES: [u32; 10] = [32, 40, 48, 64, 96, 192, 208, 240, 424, 448];

/// What Windows calls the user in the registry.
fn sid() -> Option<String> {
    unsafe {
        let mut t = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t).ok()?;
        // Of `u64`, because what is written there has to be aligned.
        let (mut b, mut n) = ([0u64; 32], 0);
        let ok = GetTokenInformation(t, TokenUser, Some(b.as_mut_ptr() as _), size_of_val(&b) as u32, &mut n).is_ok();
        let _ = CloseHandle(t);
        if !ok {
            return None;
        }
        let mut s = PWSTR::null();
        ConvertSidToStringSidW((*(b.as_ptr() as *const TOKEN_USER)).User.Sid, &mut s).ok()?;
        let text = s.to_string().ok();
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(s.0 as _)));
        text
    }
}

/// The smallest one that is big enough comes first, then the bigger ones, then the rest from the biggest down.
fn order(px: u32) -> impl Iterator<Item = u32> {
    SIZES.into_iter().filter(move |s| *s >= px).chain(SIZES.into_iter().rev().filter(move |s| *s < px))
}

/// The picture of the account, also of a Microsoft account; `None` if nobody has chosen one.
pub fn picture(px: u32) -> Option<Pixels> {
    let key = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\AccountPicture\Users\{}", sid()?);
    order(px).filter_map(|s| reg_text(HKEY_LOCAL_MACHINE, &key, &format!("Image{s}"))).find_map(|p| image::load(&p, px).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_user_has_a_name_in_the_registry() {
        assert!(sid().is_some_and(|s| s.starts_with("S-1-5-")));
    }
    #[test]
    fn a_sharp_picture_is_preferred() {
        assert_eq!(order(100).take(2).collect::<Vec<_>>(), [192, 208]);
        assert_eq!(order(100).last(), Some(32));
        assert_eq!(order(1000).next(), Some(448));
    }
}
