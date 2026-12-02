use latticeroute::Amount;
use latticeroute::orderbook::{BookError, BookSide, OrderBook, PriceLevel};

fn level(price: u64, lots: u64) -> PriceLevel {
    PriceLevel {
        price: Amount::from(price),
        lots: Amount::from(lots),
    }
}

#[test]
fn orderbook_replays_integer_lots_across_price_levels_with_taker_fees() {
    let mut book = OrderBook {
        base_lot: Amount::from(2),
        fee_bps: 100,
        bids: vec![level(10, 3), level(9, 7)],
        asks: vec![level(11, 1), level(13, 4)],
    };
    let sale = book
        .quote_exact_input(BookSide::SellBase, Amount::from(9))
        .unwrap();
    assert_eq!(sale.amount_out, Amount::from(39));
    assert_eq!(sale.fee, Amount::ONE);
    assert_eq!(sale.fills, [Amount::from(3), Amount::ONE]);
    let buy = book
        .quote_exact_input(BookSide::BuyBase, Amount::from(38))
        .unwrap();
    assert_eq!(buy.amount_out, Amount::from(6));
    assert_eq!(buy.fee, Amount::ONE);
    assert_eq!(
        book.quote_exact_input(BookSide::BuyBase, Amount::ONE),
        Err(BookError::BelowFee)
    );
    assert_eq!(
        book.quote_exact_input(BookSide::BuyBase, Amount::from(41)),
        Err(BookError::Unfilled(Amount::from(3)))
    );
    book.fee_bps = 0;
    assert_eq!(
        book.quote_exact_input(BookSide::SellBase, Amount::from(22)),
        Err(BookError::Unfilled(Amount::from(2)))
    );
    book.asks[0].price = Amount::from(10);
    assert_eq!(book.validate(), Err(BookError::PriceOrder));
}
