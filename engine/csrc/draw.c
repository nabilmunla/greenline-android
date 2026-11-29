/*
 * 0.1.14 fix: draw a display list or a page into a pixmap with the draw device closed INSIDE a
 * MuPDF try.
 *
 * The mupdf crate (0.8.0) closes a device in `Drop`, with no try around it. When a draw is stopped
 * part way (cookie abort) while a clip or group is open, MuPDF's draw device still has it on its
 * stack and closing it throws "items left on stack in draw device". With no try frame MuPDF calls
 * exit(1): the app just closed (phone, 0.1.13 diagnostic build). Here the throw is caught and
 * returned as an error code; the device is always dropped.
 *
 * Exactly what the crate did before: fz_new_draw_device(ctx, fz_identity, pix) (the crate's
 * from_pixmap with an infinite clip), then fz_run_display_list or fz_run_page with the cookie.
 */
#include "mupdf/fitz.h"
#include <string.h>

int gl_draw(fz_context *ctx, fz_display_list *list, fz_page *page, fz_pixmap *pix,
	fz_matrix ctm, fz_rect area, fz_cookie *cookie, char *msg, size_t msg_len)
{
	fz_device *dev = NULL;
	int code = 0;
	fz_var(dev);

	if (msg && msg_len)
		msg[0] = 0;
	fz_try(ctx)
	{
		dev = fz_new_draw_device(ctx, fz_identity, pix);
		if (list)
			fz_run_display_list(ctx, list, dev, ctm, area, cookie);
		else
			fz_run_page(ctx, page, dev, ctm, cookie);
		fz_close_device(ctx, dev);
	}
	fz_always(ctx)
		fz_drop_device(ctx, dev);
	fz_catch(ctx)
	{
		/* fz_convert_error also marks the error as handled (no "UNHANDLED EXCEPTION" at the next throw). */
		const char *m = fz_convert_error(ctx, &code);
		if (code == 0)
			code = FZ_ERROR_GENERIC;
		if (msg && msg_len)
		{
			strncpy(msg, m ? m : "", msg_len - 1);
			msg[msg_len - 1] = 0;
		}
	}
	return code;
}
