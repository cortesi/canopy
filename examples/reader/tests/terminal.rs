//! Reader driven through a real terminal, verifying native Kitty graphics for
//! Markdown images end to end against `pronk`.

#[cfg(test)]
mod tests {
    use std::fs;

    use anyhow::{Context, Result};
    use canopy_mcp::ScreenSize;
    use canopy_term::{TermCommand, TermHost};

    /// Wait until the Markdown reader displays `text`, has finished any inline
    /// image resource loading (`expect_images` hides `"Image:"` fallback text),
    /// and reports `ready()`.
    async fn wait_for_page(app: &TermHost, text: &str, expect_images: bool) -> Result<()> {
        let image_guard = if expect_images {
            "and not canopy.shows(\"Image:\")"
        } else {
            ""
        };
        let script = format!(
            r#"local reader = assert(canopy.find_node("**/markdown"))
            canopy.wait_for(function()
                return canopy.shows({text:?}) {image_guard}
                    and canopy.run(command.markdown.ready(), reader)
            end, 30000)"#
        );
        app.eval(&script).await?;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn markdown_kitty_images_render_multi_size_scroll_clip_and_gc_in_a_real_terminal()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(
            dir.path().join("swatch.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200"><rect width="400" height="200" fill="#20a0ff"/></svg>"##,
        )?;
        fs::write(
            dir.path().join("other.md"),
            "# Other Page\n\nNo images on this page.\n",
        )?;
        let mut doc = String::from(
            "# Gallery\n\nGo to [Other](other.md).\n\n![[swatch.svg|120]]\n\n![[swatch.svg|320]]\n\n",
        );
        for i in 1..=25 {
            doc.push_str(&format!("Trailing paragraph {i} keeps scrolling room.\n\n"));
        }
        let doc_path = dir.path().join("doc.md");
        fs::write(&doc_path, doc)?;

        // Kitty placeholder IDs require color, even on a NO_COLOR test host.
        let command = TermCommand::new(env!("CARGO_BIN_EXE_reader"))
            .env("NO_COLOR", "")
            .args([
                "--mcp={socket}",
                doc_path.to_str().context("utf8 temp path")?,
            ]);
        let mut app = TermHost::start(
            command,
            ScreenSize {
                width: 80,
                height: 26,
            },
        )
        .await?;
        wait_for_page(&app, "Go to Other.", true).await?;

        // 1. Both sizes of the same SVG destination render simultaneously as
        //    distinct U=1 Kitty placeholder placements with intact pixels.
        let stats = app.graphics_stats().await?;
        assert_eq!(
            stats.image_count, 2,
            "expected 2 distinct Kitty images for 2 sizes of swatch.svg"
        );
        assert_eq!(
            stats.virtual_placements, 2,
            "expected 2 virtual U=1 placements"
        );
        let mut placements = app.renderable_graphics().await?;
        assert_eq!(placements.len(), 2);
        placements.sort_by_key(|p| p.start_line);
        let small = placements[0].clone();
        let large = placements[1].clone();
        assert_ne!(small.image_id, large.image_id);
        assert!(small.is_placeholder && large.is_placeholder);
        assert_eq!((small.image.width, small.image.height), (400, 200));
        assert_eq!((large.image.width, large.image.height), (400, 200));
        assert_eq!(&small.image.rgba[0..4], &[0x20, 0xa0, 0xff, 0xff]);
        assert!(
            small.cols < large.cols && small.rows < large.rows,
            "expected small ({}x{}) < large ({}x{})",
            small.cols,
            small.rows,
            large.cols,
            large.rows
        );
        assert!(
            small.rows >= 3,
            "small image needs >= 3 rows for partial scroll clipping, got {}",
            small.rows
        );

        // 2. Scrolling down partially clips the top image in pronk (src_y > 0,
        //    narrower src_height) without re-uploading pixels for either image.
        let scroll_lines = small.start_line + 2;
        let down_keys = vec!["j"; scroll_lines];
        app.keys(&down_keys).await?;

        let mut scrolled = app.renderable_graphics().await?;
        assert_eq!(scrolled.len(), 2);
        scrolled.sort_by_key(|p| p.start_line);
        let clipped = &scrolled[0];
        let shifted = &scrolled[1];
        assert_eq!(clipped.image_id, small.image_id);
        assert_eq!(
            clipped.generation, small.generation,
            "scrolling must not re-upload Kitty image pixels"
        );
        assert_eq!(shifted.image_id, large.image_id);
        assert_eq!(
            shifted.generation, large.generation,
            "scrolling must not re-upload Kitty image pixels"
        );
        assert_eq!(clipped.start_line, 0);
        assert!(
            clipped.rows < small.rows,
            "scrolled top image should occupy fewer visible rows: {} -> {}",
            small.rows,
            clipped.rows
        );
        assert!(
            clipped.src_y > 0 && clipped.src_height < 200,
            "pronk should crop scrolled U=1 placeholder: src_y={}, src_height={}",
            clipped.src_y,
            clipped.src_height
        );

        // 3. Opening the source inspector modal over the document hides every
        //    Kitty placement (zero bleed-through); pressing Escape restores
        //    both placements cleanly.
        app.keys(&["g", "ctrl+s"]).await?;
        assert!(
            app.renderable_graphics().await?.is_empty(),
            "source inspector modal must not bleed Kitty graphics through"
        );
        app.keys(&["esc"]).await?;
        assert_eq!(
            app.renderable_graphics().await?.len(),
            2,
            "closing the inspector must restore both Kitty placements"
        );

        // 4. Navigating to a page with no images GCs every Kitty image in
        //    pronk; returning with Backspace restores both placements cleanly.
        app.keys(&["tab", "enter"]).await?;
        wait_for_page(&app, "No images on this page.", false).await?;
        assert_eq!(
            app.graphics_stats().await?.image_count,
            0,
            "leaving an image page must GC all uploaded Kitty images"
        );
        assert!(app.renderable_graphics().await?.is_empty());

        app.keys(&["backspace"]).await?;
        wait_for_page(&app, "Go to Other.", true).await?;
        assert_eq!(
            app.graphics_stats().await?.image_count,
            2,
            "returning with Backspace must restore both Kitty placements"
        );
        assert_eq!(app.renderable_graphics().await?.len(), 2);

        app.stop().await
    }
}
