//! 同一批答卷仅当前页保留解码像素，其余页保留原始压缩数据与各自的成绩。
use crate::core::sheet::*;
use std::path::PathBuf;

pub struct Scan {
    pub name: String,
    pub bytes: Vec<u8>,
    pub grade: Option<SheetGradeResult>,
}

pub fn load(paths: &[PathBuf]) -> anyhow::Result<Vec<Scan>> {
    let mut pages = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
        {
            #[cfg(windows)]
            render_pdf(path, &name, &mut pages)?;
            #[cfg(not(windows))]
            anyhow::bail!("PDF 导入需要 Windows");
        } else {
            let bytes = std::fs::read(path)?;
            image::load_from_memory(&bytes)?;
            pages.push(Scan {
                name,
                bytes,
                grade: None,
            });
        }
    }
    anyhow::ensure!(!pages.is_empty(), "没有可导入的页面");
    Ok(pages)
}

#[cfg(windows)]
fn render_pdf(path: &std::path::Path, name: &str, pages: &mut Vec<Scan>) -> anyhow::Result<()> {
    use windows::{
        core::HSTRING,
        Data::Pdf::*,
        Storage::{StorageFile, Streams::*},
        Win32::System::WinRT::*,
    };
    // 在独立导入线程中等待 WinRT，不阻塞界面线程。
    unsafe {
        RoInitialize(RO_INIT_MULTITHREADED)?;
    }
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { RoUninitialize() }
        }
    }
    let _apartment = Apartment;
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))?.join()?;
    let doc = PdfDocument::LoadFromFileAsync(&file)?.join()?;
    for i in 0..doc.PageCount()? {
        let page = doc.GetPage(i)?;
        let size = page.Size()?;
        let opts = PdfPageRenderOptions::new()?;
        let scale = (2400.0 / size.Width.max(size.Height)).min(2.0);
        opts.SetDestinationWidth((size.Width * scale).round().max(1.) as u32)?;
        opts.SetDestinationHeight((size.Height * scale).round().max(1.) as u32)?;
        let stream = InMemoryRandomAccessStream::new()?;
        page.RenderWithOptionsToStreamAsync(&stream, &opts)?
            .join()?;
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
        let len = u32::try_from(stream.Size()?)?;
        anyhow::ensure!(
            len > 0 && reader.LoadAsync(len)?.join()? == len,
            "PDF 第 {} 页读取不完整",
            i + 1
        );
        let mut bytes = vec![0; len as usize];
        reader.ReadBytes(&mut bytes)?;
        page.Close()?;
        pages.push(Scan {
            name: format!("{name}-第{}页.png", i + 1),
            bytes,
            grade: None,
        });
    }
    Ok(())
}

pub fn pending(q: &QuestionGradeResult) -> bool {
    q.confidence <= 0.
        && q.awarded_score <= 0.
        && (q.comment.contains("未评分") || q.comment.contains("拒绝判分"))
}

pub fn correct(result: &mut SheetGradeResult, index: usize, score: f64) -> anyhow::Result<()> {
    let q = result
        .questions
        .get_mut(index)
        .ok_or_else(|| anyhow::anyhow!("请先选择题区"))?;
    anyhow::ensure!(
        (0.0..=q.full_score).contains(&score),
        "请输入 0 到 {} 之间的分数",
        q.full_score
    );
    q.manual = true;
    q.awarded_score = score;
    q.status = if score == q.full_score {
        GradeStatus::Full
    } else if score == 0. {
        GradeStatus::Zero
    } else {
        GradeStatus::Partial
    };
    q.confidence = 1.;
    q.comment = "人工给分".into();
    result.total_score = result.questions.iter().map(|q| q.awarded_score).sum();
    Ok(())
}

pub fn annotate(
    pixels: Vec<u8>,
    w: u32,
    h: u32,
    grade: &SheetGradeResult,
) -> anyhow::Result<image::RgbaImage> {
    use ab_glyph::{point, Font, FontVec, ScaleFont};
    anyhow::ensure!(
        !grade.questions.iter().any(pending),
        "仍有未评分题，请先人工给分"
    );
    let mut image =
        image::RgbaImage::from_raw(w, h, pixels).ok_or_else(|| anyhow::anyhow!("图片尺寸异常"))?;
    let fonts = PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:/Windows".into()))
        .join("Fonts");
    let font = FontVec::try_from_vec(std::fs::read(fonts.join("msyh.ttc"))?)?;
    let symbol = FontVec::try_from_vec(std::fs::read(fonts.join("seguisym.ttf"))?)?;
    for stamp in generate_stamps_for_sheet(grade) {
        let side = w.min(h) as f32;
        let (text, size, face) = match stamp.kind {
            StampType::Checkmark => ("✓".to_owned(), 0.043, &symbol),
            StampType::Cross => ("×".to_owned(), 0.043, &symbol),
            StampType::HalfCheck => ("½".to_owned(), 0.034, &font),
            StampType::TotalBadge => (stamp.text.unwrap_or_default(), 0.06, &font),
            StampType::ScoreBadge => (stamp.text.unwrap_or_default(), 0.029, &font),
            StampType::TextComment => (
                stamp.text.unwrap_or_default().chars().take(20).collect(),
                0.018,
                &font,
            ),
        };
        let f = face.as_scaled((side * size).max(10.));
        let width: f32 = text.chars().map(|c| f.h_advance(f.glyph_id(c))).sum();
        let mut cursor = point(
            (stamp.x as f32 * w as f32 - width / 2.)
                .min(w as f32 - width - 2.)
                .max(0.),
            (stamp.y as f32 * h as f32 + f.height() / 3.)
                .max(f.ascent())
                .min(h as f32 + f.descent()),
        );
        for c in text.chars() {
            let mut glyph = f.scaled_glyph(c);
            glyph.position = cursor;
            cursor.x += f.h_advance(glyph.id);
            if let Some(outline) = face.outline_glyph(glyph) {
                let bounds = outline.px_bounds();
                outline.draw(|x, y, a| {
                    if let Some(px) = image.get_pixel_mut_checked(
                        (bounds.min.x + x as f32) as u32,
                        (bounds.min.y + y as f32) as u32,
                    ) {
                        image::Pixel::blend(px, &image::Rgba([217, 38, 38, (255. * a) as u8]));
                    }
                });
            }
        }
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incomplete_scores_cannot_be_stamped_as_zero() {
        let mut grade = SheetGradeResult::from_questions(
            "A",
            "1.png",
            vec![failed_subjective_region(&SheetRegion {
                full_score: 5.,
                ..Default::default()
            })],
            "today",
        );
        assert!(annotate(vec![255; 400 * 600 * 4], 400, 600, &grade).is_err());
        assert!(correct(&mut grade, 0, 5.1).is_err());
        correct(&mut grade, 0, 3.5).unwrap();
        assert_eq!(grade.total_score, 3.5);
        assert_eq!(grade.questions[0].status, GradeStatus::Partial);
        let img = annotate(vec![255; 400 * 600 * 4], 400, 600, &grade).unwrap();
        assert!(img.pixels().any(|p| p[0] > 150 && p[1] < 90));
    }

    #[cfg(windows)]
    #[test]
    fn renders_two_real_pdf_pages_in_order() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("试卷.pdf");
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = String::from("xref\n0 5\n0000000000 65535 f \n");
        for (i, obj) in [
            " /Type /Catalog /Pages 2 0 R",
            " /Type /Pages /Kids [3 0 R 4 0 R] /Count 2",
            " /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << >>",
            " /Type /Page /Parent 2 0 R /MediaBox [0 0 100 200] /Resources << >>",
        ]
        .iter()
        .enumerate()
        {
            offsets += &format!("{:010} 00000 n \n", pdf.len());
            pdf += &format!("{} 0 obj <<{} >> endobj\n", i + 1, obj);
        }
        pdf += &format!(
            "{offsets}trailer << /Root 1 0 R /Size 5 >>\nstartxref\n{}\n%%EOF",
            pdf.len()
        );
        std::fs::write(&path, pdf).unwrap();
        let pages = load(&[path.clone()]).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert_eq!(pages.len(), 2);
        let a = image::load_from_memory(&pages[0].bytes).unwrap();
        let b = image::load_from_memory(&pages[1].bytes).unwrap();
        assert!(a.width() > a.height() && b.width() < b.height());
    }
}
