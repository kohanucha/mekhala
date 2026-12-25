use super::*;
use crate::common::test_helpers::MockStorage;
use futures::executor::block_on;
use serde_json::json;

fn metered() -> (ReadMeter<MockStorage>, Rc<Cell<u64>>) {
    let rows = Rc::new(Cell::new(0));
    (ReadMeter::new(MockStorage::new(), Rc::clone(&rows)), rows)
}

#[test]
fn test_every_key_asked_is_a_row_read() {
    block_on(async {
        let (storage, rows) = metered();
        let entries = HashMap::from([("a".to_string(), json!(1)), ("b".to_string(), json!(2))]);
        storage.put_batch(entries).await.unwrap();
        storage.delete_batch(vec!["x".into()]).await.unwrap();
        assert_eq!(rows.get(), 0, "writes are not reads");

        assert_eq!(storage.get("a").await.unwrap(), Some(json!(1)));
        assert_eq!(rows.get(), 1);
        storage.get("missing").await.unwrap();
        assert_eq!(rows.get(), 2, "a miss counts too");
        let found = storage
            .get_batch(vec!["a".into(), "b".into(), "c".into()])
            .await
            .unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(rows.get(), 5);
    });
}

#[test]
fn test_a_listing_counts_its_rows_and_at_least_one() {
    block_on(async {
        let (storage, rows) = metered();
        let entries = HashMap::from([
            ("p:1".to_string(), json!(1)),
            ("p:2".to_string(), json!(2)),
            ("p:3".to_string(), json!(3)),
        ]);
        storage.put_batch(entries).await.unwrap();

        assert_eq!(storage.list_page("p:", None, 2).await.unwrap().len(), 2);
        assert_eq!(rows.get(), 2);
        assert_eq!(storage.list_page("q:", None, 2).await.unwrap(), []);
        assert_eq!(rows.get(), 3);
    });
}
