/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use crate::encoding;
use crate::fs::{FsError, GuestPath};
use crate::mem::ConstPtr;
use crate::Environment;
pub mod printf;

pub(crate) fn remove(env: &mut Environment, path: ConstPtr<u8>) -> i32 {
    let path = encoding::gb_to_utf8_string(env.mem.cstr_at(path));
    match env.fs.remove(GuestPath::new(&path)) {
        Ok(()) => {
            log_dbg!("remove({:?}) => 0", path);
            0
        }
        Err(FsError::DoesNotExist | FsError::NonexistentParentDir) => {
            // Mythroad SDK startup/exit routines routinely sweep optional temp files
            // (`plugins/dump0..7`, `system/ntp/hide.sys0..9`); avoid warning log spam.
            log_dbg!("remove({:?}) => -1 (not found)", path);
            -1
        }
        Err(err) => {
            // TODO: set errno
            log!("Warning: remove({:?}) failed with {:?}, returning -1", path, err);
            -1
        }
    }
}
