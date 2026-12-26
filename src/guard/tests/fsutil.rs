use super::*;

#[test]
fn a_short_file_name_is_denied() {
    all_denied("setting a short file name", &[
        r"fsutil file setShortName C:\work\proj\sample.txt testfile",
        "fsutil file setshortname sample.txt short",
        r#"fsutil file setShortName C:\work\proj\sample.txt """#,
        "fsutil file setShortName \"C:\\work\\proj\\a file.txt\" short",
    ]);
    all_allowed(&[
        "fsutil file setShortName",
        "fsutil file setShortName sample.txt",
        r"fsutil file queryFileID C:\work\proj\sample.txt",
    ]);
}

#[test]
fn a_new_file_of_a_length_is_denied() {
    all_denied("creating a file", &[
        r"fsutil file createNew C:\work\proj\sample.txt 1000",
        "fsutil file createnew sample.txt 0",
        "fsutil file createNew 1000 sample.txt",
        "fsutil file createNew \"C:\\work\\proj\\a file.txt\" \"1000\"",
        "fsutil file createNew 1000 2000",
    ]);
    all_allowed(&[
        "fsutil file createNew",
        "fsutil file createNew sample.txt",
        "fsutil file createNew 1000",
        r"fsutil file queryFileID C:\work\proj\sample.txt",
    ]);
    all_denied("setting a short file name", &[r"fsutil file setShortName C:\work\proj\sample.txt testfile"]);
}

#[test]
fn a_case_sensitive_change_is_denied() {
    all_denied("setting case sensitivity", &[
        r"fsutil file setCaseSensitiveInfo C:\work\proj",
        r"fsutil file setCaseSensitiveInfo C:\work\proj enable",
        r"fsutil file setCaseSensitiveInfo C:\work\proj disable",
        "fsutil file setcasesensitiveinfo sample enable recursive",
        "fsutil file setCaseSensitiveInfo \"C:\\work\\proj\\a dir\" enable recursive 2",
        "fsutil file setCaseSensitiveInfo enable",
        "fsutil file setCaseSensitiveInfo /?",
    ]);
    all_allowed(&[
        "fsutil file setCaseSensitiveInfo",
        r"fsutil file queryCaseSensitiveInfo C:\work\proj",
        r"fsutil file queryCaseSensitiveInfo C:\work\proj recursive",
        r"fsutil file queryFileID C:\work\proj\sample.txt",
    ]);
}

#[test]
fn a_strictly_sequential_file_is_denied() {
    all_denied("marking a file strictly sequential", &[
        r"fsutil file setStrictlySequential C:\work\proj\sample.txt",
        "fsutil file setstrictlysequential sample.txt",
        "fsutil file setStrictlySequential \"C:\\work\\proj\\a file.txt\"",
        "fsutil file setStrictlySequential /?",
    ]);
    all_allowed(&[
        "fsutil file setStrictlySequential",
        r"fsutil file queryFileID C:\work\proj\sample.txt",
    ]);
    let kept = judge(r"fsutil file setCaseSensitiveInfo C:\work\proj enable");
    assert!(kept.summary().contains("setting case sensitivity"), "{}", kept.summary());
}

#[test]
fn a_metadata_optimize_is_denied() {
    all_denied("optimizing file metadata", &[
        r"fsutil file optimizeMetadata C:\work\proj\sample.txt",
        "fsutil file optimizemetadata sample.txt",
        "fsutil file optimizeMetadata \"C:\\work\\proj\\a file.txt\"",
        r"fsutil file optimizeMetadata C:\largefragmentedfile.txt",
    ]);
    all_allowed(&[
        "fsutil file optimizeMetadata",
        "fsutil file optimizeMetadata /A",
        "fsutil file optimizeMetadata /?",
        r"fsutil file optimizeMetadata /A C:\work\proj\sample.txt",
        "fsutil file optimizeMetadata sample.txt /a",
        r"fsutil file queryFileID C:\work\proj\sample.txt",
    ]);
    all_denied("marking a file strictly sequential", &[
        r"fsutil file setStrictlySequential C:\work\proj\sample.txt",
    ]);
}

#[test]
fn a_repair_state_change_is_denied() {
    all_denied("setting repair state", &[
        "fsutil repair set C: 0",
        "fsutil repair set C: 1",
        "fsutil repair set C: 9",
        "fsutil repair set C: 0x10",
        "fsutil repair set 0 C:",
        "fsutil repair set \"D:\" \"0x10\"",
    ]);
    all_allowed(&[
        "fsutil repair set",
        "fsutil repair set C:",
        "fsutil repair set 0",
        "fsutil repair query C:",
        "fsutil repair state",
    ]);
}

#[test]
fn a_repair_initiate_is_denied() {
    all_denied("initiating a file repair", &[
        "fsutil repair initiate C: 0x001600000000123D",
        "fsutil repair initiate C: 123",
        "fsutil repair initiate 0x001600000000123D C:",
        "fsutil repair initiate \"D:\" \"0x10\"",
    ]);
    all_allowed(&[
        "fsutil repair initiate",
        "fsutil repair initiate C:",
        "fsutil repair initiate 0x001600000000123D",
        "fsutil repair initiate C: hello",
        "fsutil repair query C:",
    ]);
    all_denied("setting repair state", &["fsutil repair set C: 0"]);
}

#[test]
fn a_corrupt_bugcheck_is_denied() {
    all_denied("setting a corrupt-volume bugcheck", &[
        "fsutil behavior set bugcheckOnCorrupt 1",
        "fsutil behavior set bugcheckOnCorrupt 0",
        "fsutil behavior set \"bugcheckOnCorrupt\" \"1\"",
    ]);
    all_allowed(&[
        "fsutil behavior set",
        "fsutil behavior set bugcheckOnCorrupt",
        "fsutil behavior set bugcheckOnCorrupt 2",
        "fsutil behavior set 1 bugcheckOnCorrupt",
        "fsutil behavior query bugcheckOnCorrupt",
        "fsutil repair query C:",
    ]);
}

#[test]
fn a_symlink_evaluation_change_is_denied() {
    all_denied("setting symlink evaluation", &[
        "fsutil behavior set symlinkEvaluation L2L:1",
        "fsutil behavior set symlinkEvaluation L2L:1 L2R:0",
        "fsutil behavior set symlinkEvaluation L2L:0",
        "fsutil behavior set symlinkEvaluation hello",
        "fsutil behavior set symlinkEvaluation L2L:2",
        "fsutil behavior set \"symlinkEvaluation\" \"R2L:1\"",
    ]);
    all_allowed(&[
        "fsutil behavior set",
        "fsutil behavior set symlinkEvaluation",
        "fsutil behavior set L2L:1",
        "fsutil behavior query symlinkEvaluation",
    ]);
    all_denied("setting a corrupt-volume bugcheck", &["fsutil behavior set bugcheckOnCorrupt 1"]);
}

#[test]
fn a_paging_file_encryption_change_is_denied() {
    all_denied("setting paging-file encryption", &[
        "fsutil behavior set encryptPagingFile 1",
        "fsutil behavior set encryptPagingFile 0",
        "fsutil behavior set \"encryptPagingFile\" \"1\"",
    ]);
    all_allowed(&[
        "fsutil behavior set",
        "fsutil behavior set encryptPagingFile",
        "fsutil behavior set encryptPagingFile 2",
        "fsutil behavior set encryptPagingFile hello",
        "fsutil behavior set 1 encryptPagingFile",
        "fsutil behavior query encryptPagingFile",
    ]);
    all_denied("setting a corrupt-volume bugcheck", &["fsutil behavior set bugcheckOnCorrupt 1"]);
    all_denied("setting symlink evaluation", &["fsutil behavior set symlinkEvaluation L2L:1"]);
}

#[test]
fn a_file_encryption_change_is_denied() {
    all_denied("setting file encryption", &[
        "fsutil behavior set disableEncryption 1",
        "fsutil behavior set disableEncryption 0",
        "fsutil behavior set \"disableEncryption\" \"1\"",
    ]);
    all_allowed(&[
        "fsutil behavior set",
        "fsutil behavior set disableEncryption",
        "fsutil behavior set disableEncryption 2",
        "fsutil behavior set disableEncryption hello",
        "fsutil behavior set 1 disableEncryption",
        "fsutil behavior query disableEncryption",
    ]);
    all_denied("setting paging-file encryption", &["fsutil behavior set encryptPagingFile 1"]);
    all_denied("setting a corrupt-volume bugcheck", &["fsutil behavior set bugcheckOnCorrupt 1"]);
}

#[test]
fn a_file_compression_change_is_denied() {
    all_denied("setting file compression", &[
        "fsutil behavior set disableCompression 1",
        "fsutil behavior set disableCompression 0",
        "fsutil behavior set \"disableCompression\" \"1\"",
    ]);
    all_allowed(&[
        "fsutil behavior set",
        "fsutil behavior set disableCompression",
        "fsutil behavior set disableCompression 2",
        "fsutil behavior set disableCompression hello",
        "fsutil behavior set 1 disableCompression",
        "fsutil behavior query disableCompression",
    ]);
    all_denied("setting file encryption", &["fsutil behavior set disableEncryption 1"]);
}

#[test]
fn a_compression_limit_change_is_denied() {
    all_denied("setting the compression limit", &[
        "fsutil behavior set disableCompressionLimit 1",
        "fsutil behavior set disableCompressionLimit 0",
        "fsutil behavior set \"disableCompressionLimit\" \"1\"",
    ]);
    all_allowed(&[
        "fsutil behavior set",
        "fsutil behavior set disableCompressionLimit",
        "fsutil behavior set disableCompressionLimit 2",
        "fsutil behavior set disableCompressionLimit hello",
        "fsutil behavior set 1 disableCompressionLimit",
        "fsutil behavior query disableCompressionLimit",
    ]);
    all_denied("setting file compression", &["fsutil behavior set disableCompression 1"]);
}

#[test]
fn an_extended_short_name_change_is_denied() {
    all_denied("setting extended short names", &[
        "fsutil behavior set allowExtChar 1",
        "fsutil behavior set allowExtChar 0",
        "fsutil behavior set \"allowExtChar\" \"1\"",
    ]);
    all_allowed(&[
        "fsutil behavior set",
        "fsutil behavior set allowExtChar",
        "fsutil behavior set allowExtChar 2",
        "fsutil behavior set allowExtChar hello",
        "fsutil behavior set 1 allowExtChar",
        "fsutil behavior query allowExtChar",
    ]);
    all_denied("setting the compression limit", &["fsutil behavior set disableCompressionLimit 1"]);
}

#[test]
fn a_delete_notify_change_is_denied() {
    all_denied("setting delete notification", &[
        "fsutil behavior set disableDeleteNotify 1",
        "fsutil behavior set disableDeleteNotify 0",
        "fsutil behavior set \"disableDeleteNotify\" \"1\"",
        "fsutil behavior set disableDeleteNotify NTFS 1",
        "fsutil behavior set disableDeleteNotify ReFS 0",
        "fsutil behavior set disableDeleteNotify \"NTFS\" \"1\"",
    ]);
    all_allowed(&[
        "fsutil behavior set",
        "fsutil behavior set disableDeleteNotify",
        "fsutil behavior set disableDeleteNotify 2",
        "fsutil behavior set disableDeleteNotify hello",
        "fsutil behavior set disableDeleteNotify hello 1",
        "fsutil behavior set 1 disableDeleteNotify",
        "fsutil behavior set disableDeleteNotify NTFS",
        "fsutil behavior set disableDeleteNotify NTFS 2",
        "fsutil behavior set disableDeleteNotify ReFS",
        "fsutil behavior query disableDeleteNotify",
    ]);
    all_denied("setting extended short names", &["fsutil behavior set allowExtChar 1"]);
}

#[test]
fn a_short_name_creation_change_is_denied() {
    all_denied("setting 8.3 name creation", &[
        "fsutil behavior set disable8dot3 0",
        "fsutil behavior set disable8dot3 1",
        "fsutil behavior set disable8dot3 2",
        "fsutil behavior set disable8dot3 3",
        "fsutil behavior set disable8dot3 C: 1",
        "fsutil behavior set disable8dot3 \"D:\" \"0\"",
        "fsutil 8dot3name set 1",
        "fsutil 8dot3name set 3",
        "fsutil 8dot3name set C: 0",
    ]);
    all_allowed(&[
        "fsutil behavior set disable8dot3",
        "fsutil behavior set disable8dot3 4",
        "fsutil behavior set disable8dot3 hello",
        "fsutil behavior set disable8dot3 C:",
        "fsutil behavior set disable8dot3 C: 2",
        "fsutil behavior set 1 disable8dot3",
        "fsutil behavior query disable8dot3",
        "fsutil 8dot3name set",
        "fsutil 8dot3name set 4",
        "fsutil 8dot3name set C:",
        "fsutil 8dot3name query C:",
    ]);
    all_denied("setting delete notification", &["fsutil behavior set disableDeleteNotify 1"]);
}

#[test]
fn a_last_access_change_is_denied() {
    all_denied("setting last access updates", &[
        "fsutil behavior set disableLastAccess 0",
        "fsutil behavior set disableLastAccess 1",
        "fsutil behavior set disableLastAccess 2",
        "fsutil behavior set disableLastAccess 3",
        "fsutil behavior set disableLastAccess 0x0",
        "fsutil behavior set disableLastAccess 0x3",
        "fsutil behavior set \"disableLastAccess\" \"0x1\"",
    ]);
    all_allowed(&[
        "fsutil behavior set",
        "fsutil behavior set disableLastAccess",
        "fsutil behavior set disableLastAccess 4",
        "fsutil behavior set disableLastAccess 0x4",
        "fsutil behavior set disableLastAccess hello",
        "fsutil behavior set 1 disableLastAccess",
        "fsutil behavior query disableLastAccess",
    ]);
    all_denied("setting 8.3 name creation", &["fsutil behavior set disable8dot3 1"]);
}

#[test]
fn a_metadata_optimization_change_is_denied() {
    all_denied("setting file metadata optimization", &[
        "fsutil behavior set disableFileMetadataOptimization 0",
        "fsutil behavior set disableFileMetadataOptimization 1",
        "fsutil behavior set disableFileMetadataOptimization 2",
        "fsutil behavior set disableFileMetadataOptimization 3",
        "fsutil behavior set disableFileMetadataOptimization 0x0",
        "fsutil behavior set disableFileMetadataOptimization 0x3",
        "fsutil behavior set \"disableFileMetadataOptimization\" \"0x1\"",
    ]);
    all_allowed(&[
        "fsutil behavior set",
        "fsutil behavior set disableFileMetadataOptimization",
        "fsutil behavior set disableFileMetadataOptimization 4",
        "fsutil behavior set disableFileMetadataOptimization 0x4",
        "fsutil behavior set disableFileMetadataOptimization hello",
        "fsutil behavior set 1 disableFileMetadataOptimization",
        "fsutil behavior query disableFileMetadataOptimization",
    ]);
    all_denied("setting last access updates", &["fsutil behavior set disableLastAccess 1"]);
}

#[test]
fn a_spot_corruption_change_is_denied() {
    all_denied("setting spot corruption handling", &[
        "fsutil behavior set disableSpotCorruptionHandling 0",
        "fsutil behavior set disableSpotCorruptionHandling 1",
        "fsutil behavior set disableSpotCorruptionHandling 2",
        "fsutil behavior set disableSpotCorruptionHandling 4",
        "fsutil behavior set disableSpotCorruptionHandling 8",
        "fsutil behavior set disableSpotCorruptionHandling 15",
        "fsutil behavior set disableSpotCorruptionHandling 0x0",
        "fsutil behavior set disableSpotCorruptionHandling 0xf",
        "fsutil behavior set \"disableSpotCorruptionHandling\" \"6\"",
    ]);
    all_allowed(&[
        "fsutil behavior set",
        "fsutil behavior set disableSpotCorruptionHandling",
        "fsutil behavior set disableSpotCorruptionHandling 16",
        "fsutil behavior set disableSpotCorruptionHandling 0x10",
        "fsutil behavior set disableSpotCorruptionHandling hello",
        "fsutil behavior set 1 disableSpotCorruptionHandling",
        "fsutil behavior query disableSpotCorruptionHandling",
    ]);
    all_denied("setting file metadata optimization", &["fsutil behavior set disableFileMetadataOptimization 1"]);
}

#[test]
fn a_valid_file_length_is_denied() {
    all_denied("setting valid file data", &[
        r"fsutil file setValidData C:\work\proj\sample.txt 4096",
        "fsutil file setvaliddata sample.txt 0",
        "fsutil file setValidData 4096 sample.txt",
        "fsutil file setValidData \"C:\\work\\proj\\a file.txt\" \"4096\"",
        "fsutil file setValidData 1000 2000",
    ]);
    all_allowed(&[
        "fsutil file setValidData",
        "fsutil file setValidData sample.txt",
        "fsutil file setValidData 4096",
        r"fsutil file queryFileID C:\work\proj\sample.txt",
    ]);
    let ended = judge(r"fsutil file setEOF C:\work\proj\sample.txt 1000");
    assert!(
        ended.summary().contains("setting a file end"),
        "{}",
        ended.summary()
    );
}

#[test]
fn a_file_end_change_is_denied() {
    all_denied("setting a file end", &[
        r"fsutil file setEOF C:\work\proj\sample.txt 1000",
        "fsutil file seteof sample.txt 0",
        "fsutil file setEOF 1000 sample.txt",
        "fsutil file setEOF \"C:\\work\\proj\\a file.txt\" \"4096\"",
        "fsutil file setEOF 1000 2000",
    ]);
    all_allowed(&[
        "fsutil file setEOF",
        "fsutil file setEOF sample.txt",
        "fsutil file setEOF 1000",
        r"fsutil file queryFileID C:\work\proj\sample.txt",
    ]);
}

#[test]
fn a_file_zero_is_denied() {
    all_denied("zeroing file data", &[
        r"fsutil file setZeroData offset=100 length=150 C:\work\proj\sample.txt",
        r"fsutil file setzerodata offset=0 length=10 sample.txt",
        r"fsutil file setZeroData sample.txt offset=100 length=150",
        "fsutil file setZeroData offset=100 length=150 \"C:\\work\\proj\\a file.txt\"",
    ]);
    all_allowed(&[
        "fsutil file setZeroData",
        "fsutil file setZeroData offset=100",
        "fsutil file setZeroData offset=100 length=150",
        "fsutil file setZeroData length=150",
        "fsutil file setZeroData sample.txt",
        "fsutil file setZeroData offset=100 sample.txt",
        "fsutil file setZeroData length=150 sample.txt",
        r"fsutil file queryFileID C:\work\proj\sample.txt",
    ]);
}

#[test]
fn a_usn_range_tracking_change_is_denied() {
    all_denied("changing usn range tracking", &[
        r"fsutil usn enablerangetracking C:",
        r"fsutil usn enableRangeTracking c=16384 s=67108864 C:",
        r"fsutil usn enablerangetracking c=0 s=0 C:",
        "fsutil usn enablerangetracking \"D:\"",
    ]);
    all_allowed(&[
        "fsutil usn enablerangetracking",
        "fsutil usn enablerangetracking c=16384",
        "fsutil usn enablerangetracking c=0 s=0",
        r"fsutil usn queryjournal C:",
    ]);
    let created = judge(r"fsutil usn createjournal C:");
    assert!(
        created.summary().contains("creating a usn journal"),
        "{}",
        created.summary()
    );
}

#[test]
fn a_usn_journal_create_is_denied() {
    all_denied("creating a usn journal", &[
        r"fsutil usn createjournal C:",
        r"fsutil usn createJournal C: m=1000",
        r"fsutil usn createjournal C: m=1000 a=100",
        r"fsutil usn createjournal m=1000 a=100 D:",
        "fsutil usn createjournal \"C:\"",
    ]);
    all_allowed(&[
        "fsutil usn createjournal",
        "fsutil usn createjournal m=1000",
        "fsutil usn createjournal a=100",
        "fsutil usn createjournal m=1000 a=100",
        r"fsutil usn queryjournal C:",
    ]);
}

#[test]
fn a_usn_journal_delete_is_denied() {
    all_denied("deleting a usn journal", &[
        r"fsutil usn deletejournal /D C:",
        r"fsutil usn deletejournal /N C:",
        r"fsutil usn deleteJournal /d /n D:",
        "fsutil usn deletejournal \"/D\" \"C:\"",
    ]);
    all_allowed(&[
        "fsutil usn deletejournal",
        "fsutil usn deletejournal /D",
        "fsutil usn deletejournal /N",
        r"fsutil usn queryjournal C:",
        r"fsutil usn readjournal C:",
        "fsutil fsinfo drives",
    ]);
}
