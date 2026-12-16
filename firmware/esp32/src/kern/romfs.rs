//! romfs — файлы, встроенные в прошивку (только чтение, владелец root):
//! заголовок `mtools.h` и примеры программ. Видны в tmpfs наравне с
//! обычными файлами; перезаписать их нельзя (EROFS).

type Files = &'static [(&'static str, &'static [u8])];

pub fn files() -> Files {
    if mdat_lang::russian() {
        &[
            ("mtools.h", include_bytes!("../../rootfs/ru/mtools.h")),
            ("blink.c", include_bytes!("../../rootfs/ru/blink.c")),
            ("httpd.c", include_bytes!("../../rootfs/ru/httpd.c")),
        ]
    } else {
        &[
            ("mtools.h", include_bytes!("../../rootfs/mtools.h")),
            ("blink.c", include_bytes!("../../rootfs/blink.c")),
            ("httpd.c", include_bytes!("../../rootfs/httpd.c")),
        ]
    }
}
